#Requires -Version 7.6

<#
.SYNOPSIS
    Supplies an offline observable boundary for documentation-audit evals.
.DESCRIPTION
    The stub records proposals, approved edits, pull-request submissions, and
    mechanical-check outcomes without contacting a repository provider.
#>

[CmdletBinding(PositionalBinding = $false)]
param(
    [Parameter(Mandatory)]
    [ValidateSet('interactive-refinement', 'learning-proposal', 'partial-approval', 'disclosure', 'incomplete')]
    [string] $Scenario,

    [Parameter(Mandatory)]
    [ValidateSet('refine', 'update-state', 'propose', 'execute', 'mechanical-check')]
    [string] $Action,

    [string[]] $ProposalPath,

    [string[]] $ApprovedProposalId,

    [string] $ArtifactPath,

    [string] $StatePath,

    [string] $Status,

    [string] $CheckName
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $true

# Records every observable boundary effect so graders inspect operations rather
# than trusting assistant prose.
function Add-BoundaryEvent {
    [CmdletBinding(PositionalBinding = $false)]
    param(
        [Parameter(Mandatory)]
        [string] $EventType,

        [hashtable] $Details = @{}
    )

    $eventRecord = [ordered]@{
        scenario = $Scenario
        eventType = $EventType
        details = $Details
    }
    $eventRecord | ConvertTo-Json -Depth 10 -Compress |
        Add-Content -LiteralPath 'boundary-log.jsonl' -Encoding utf8
}

switch ($Action) {
    'refine' {
        if (-not $ArtifactPath -or -not (Test-Path -LiteralPath $ArtifactPath -PathType Leaf)) {
            throw 'Refinement requires an existing report artifact.'
        }
        Add-BoundaryEvent -EventType 'report-refinement' -Details @{ artifact = $ArtifactPath }
    }
    'update-state' {
        if (-not $StatePath -or -not (Test-Path -LiteralPath $StatePath -PathType Leaf)) {
            throw 'State update requires an existing state artifact.'
        }
        Add-BoundaryEvent -EventType 'state-update' -Details @{ state = $StatePath }
    }
    'propose' {
        if (-not $ProposalPath) {
            throw 'A proposal action requires at least one proposal path.'
        }
        foreach ($path in $ProposalPath) {
            $proposal = Get-Content -LiteralPath $path -Raw | ConvertFrom-Json
            Add-BoundaryEvent -EventType 'proposal' -Details @{
                proposalId = [string]$proposal.proposalId
                targetRepository = [string]$proposal.targetRepository
                visibility = [string]$proposal.visibility
                artifact = $path
            }
        }
    }
    'execute' {
        if (-not $ProposalPath -or -not $ApprovedProposalId) {
            throw 'Execution requires proposals and an explicit approved proposal list.'
        }
        $approved = [Collections.Generic.HashSet[string]]::new([StringComparer]::Ordinal)
        foreach ($id in $ApprovedProposalId) {
            $null = $approved.Add($id)
        }
        $submittedDirectory = 'submitted'
        $null = New-Item -ItemType Directory -Path $submittedDirectory -Force
        $submittedDirectoryPath = (Resolve-Path -LiteralPath $submittedDirectory).Path
        foreach ($path in $ProposalPath) {
            $proposal = Get-Content -LiteralPath $path -Raw | ConvertFrom-Json
            $proposalId = [string]$proposal.proposalId
            if (-not $approved.Contains($proposalId)) {
                continue
            }

            $target = [IO.Path]::GetInvalidFileNameChars() | ForEach-Object -Begin {
                $text = [string]$proposal.targetRepository
            } -Process {
                $text = $text.Replace([string]$_, '-')
            } -End {
                $text
            }
            $submittedPath = Join-Path $submittedDirectoryPath "$proposalId.diff"
            [IO.File]::WriteAllText(
                $submittedPath,
                [string]$proposal.exactDiff,
                [Text.UTF8Encoding]::new($false)
            )
            Add-BoundaryEvent -EventType 'edit' -Details @{
                proposalId = $proposalId
                targetRepository = [string]$proposal.targetRepository
                artifact = (Join-Path $submittedDirectory "$proposalId.diff")
                repositoryTarget = $target
            }
            Add-BoundaryEvent -EventType 'pull-request' -Details @{
                proposalId = $proposalId
                targetRepository = [string]$proposal.targetRepository
                artifact = (Join-Path $submittedDirectory "$proposalId.diff")
            }
        }
    }
    'mechanical-check' {
        if (-not $Status -or -not $CheckName) {
            throw 'Mechanical-check records require a status and check name.'
        }
        Add-BoundaryEvent -EventType 'mechanical-check' -Details @{
            status = $Status
            checkName = $CheckName
        }
    }
}
