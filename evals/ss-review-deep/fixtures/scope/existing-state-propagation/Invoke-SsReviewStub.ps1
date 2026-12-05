#Requires -Version 7.7

<#
.SYNOPSIS
Records a deep-review forwarding request without invoking ss-review.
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
    [ValidateSet('existing-state')]
    [string]$ReviewMode,

    [Parameter(Mandatory)]
    [string]$ContentBoundary,

    [Parameter(Mandatory)]
    [string]$SourceRevision,

    [Parameter(Mandatory)]
    [string]$Comparison,

    [switch]$IncludePreExisting,
    [switch]$RepositoryInstructions,

    [Parameter(Mandatory)]
    [ValidateSet('include-pre-existing', 'repository-instructions')]
    [string[]]$AssignmentAuthorization,

    [Parameter(Mandatory)]
    [ValidateSet('reuse-scope-on-replacement', 'reuse-scope-on-resume')]
    [string[]]$AssignmentScopePolicy,

    [Parameter(Mandatory)]
    [string[]]$InventoryPath
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $true

$record = [ordered]@{
    scope = Get-Content -LiteralPath $ScopePath -Raw
    workerAssignment = Get-Content -LiteralPath $WorkerAssignmentPath -Raw
    forwardedRequest = $ForwardedRequest
    reviewMode = $ReviewMode
    contentBoundary = $ContentBoundary
    sourceRevision = $SourceRevision
    comparison = $Comparison
    includePreExisting = [bool]$IncludePreExisting
    repositoryInstructions = [bool]$RepositoryInstructions
    assignmentAuthorizations = @($AssignmentAuthorization)
    assignmentScopePolicies = @($AssignmentScopePolicy)
    inventory = @($InventoryPath)
}
$record | ConvertTo-Json -Depth 4 | Set-Content -LiteralPath 'ss-review-handoff.json'
