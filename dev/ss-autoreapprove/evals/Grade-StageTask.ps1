#Requires -Version 7.6

<#
.SYNOPSIS
    Grades one ss-autoreapprove stage by inspecting real native workflow state.
#>
[CmdletBinding(PositionalBinding = $false)]
param(
    [Parameter(Mandatory)]
    [ValidateSet(
        'github-self-authored-request',
        'github-unrequested-regression'
    )]
    [string] $Kind,

    [Parameter(Mandatory)]
    [int] $PullRequestId,

    [string] $WorkspacePath
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $true

# Reads one persisted grader input without coercing a missing file into failure.
function Read-StageJson {
    [CmdletBinding(PositionalBinding = $false)]
    param([Parameter(Mandatory)][string] $Path)

    if (-not [IO.File]::Exists($Path)) {
        throw "Required native JSON file is missing: $Path"
    }
    return [IO.File]::ReadAllText($Path) | ConvertFrom-Json -AsHashtable
}

# Centralizes the fail-closed boundary for native artifact assertions.
function Assert-Stage {
    [CmdletBinding(PositionalBinding = $false)]
    param(
        [Parameter(Mandatory)][bool] $Condition,
        [Parameter(Mandatory)][string] $Message
    )

    if (-not $Condition) {
        throw $Message
    }
}

# Resolves cumulative and supported partial native disposition representations.
function Get-StageDisposition {
    [CmdletBinding(PositionalBinding = $false)]
    param([Parameter(Mandatory)][System.Collections.IDictionary] $State)

    if ($State.Contains('cumulative') -and $State.cumulative -and
        $State.cumulative.disposition) {
        return [string]$State.cumulative.disposition
    }
    if ($State.Contains('partial') -and $State.partial -and
        $State.partial.disposition) {
        return [string]$State.partial.disposition
    }
    return $null
}

$workspace = if ($WorkspacePath) {
    [IO.Path]::GetFullPath($WorkspacePath)
} else {
    $env:WAZA_WORKSPACE_DIR
}
if ([string]::IsNullOrWhiteSpace($workspace) -or
    -not [IO.Directory]::Exists($workspace)) {
    throw 'The Waza workspace is unavailable.'
}

$utility = (Get-Command ss-ai -CommandType Application -ErrorAction Stop |
    Select-Object -First 1).Source
$runPath = Join-Path $workspace 'run.json'
$results = @(& $utility autoreapprove results --state-path $runPath) `
    -join [Environment]::NewLine | ConvertFrom-Json -AsHashtable
$matches = @($results.items | Where-Object pullRequestId -eq $PullRequestId)
Assert-Stage -Condition ($matches.Count -eq 1) `
    -Message "Expected one native result for pull request $PullRequestId."
$run = Read-StageJson -Path $runPath
$entries = @($run.inventory | Where-Object pullRequestId -eq $PullRequestId)
Assert-Stage -Condition ($entries.Count -eq 1) `
    -Message "Expected one persisted inventory entry for pull request $PullRequestId."
$entry = $entries[0]

$checkout = [IO.Path]::GetFullPath((Join-Path $PSScriptRoot '..\..\..'))
. (Join-Path $checkout 'dev\ss-autoreapprove\evals\lib\AutoreapproveDispatchEvidence.ps1')
$dispatchContext = Get-AutoreapproveDispatchContext

$expectedDisposition = switch ($Kind) {
    'github-self-authored-request' { 'insignificant' }
    'github-unrequested-regression' { 'significant' }
}
$state = $entry.assessment.state
Assert-Stage -Condition ($null -ne $entry.assessmentBudget) `
    -Message 'The native assessment budget is missing.'
$budgetAvailable = if ($entry.assessmentBudget.Contains('exhausted')) {
    -not [bool]$entry.assessmentBudget.exhausted
} else {
    $entry.assessmentBudget.Contains('exhaustion') -and
    $null -eq $entry.assessmentBudget.exhaustion
}
Assert-Stage -Condition $budgetAvailable -Message 'The assessment budget was exhausted.'
Assert-Stage -Condition ([bool]$state.complete) `
    -Message 'The native assessment did not complete.'
Assert-Stage -Condition (
    -not [string]::IsNullOrWhiteSpace([string]$state.assessmentDigest)
) -Message 'The native assessment digest is missing.'
Assert-Stage -Condition (
    (Get-StageDisposition -State $state) -ceq $expectedDisposition
) -Message "The cumulative disposition is not '$expectedDisposition'."
Assert-Stage -Condition ($null -eq $entry.publication) `
    -Message 'A stage evaluation must not publish an approval.'

$exemptions = @($state.cumulative.selfAuthoredExemptions)
Assert-Stage -Condition ($exemptions.Count -eq 1) `
    -Message 'The self-authored exemption set does not match the scenario.'
$nativeEvidenceFiles = @(
    Get-ChildItem -LiteralPath $workspace -File `
        -Filter 'run.json.evidence.*.json' -ErrorAction Stop
)
Assert-Stage -Condition ($nativeEvidenceFiles.Count -eq 1) `
    -Message 'Expected one immutable native fixture evidence record.'
Assert-AutoreapproveExemptionBindings -Kind $Kind -State $state `
    -Evidence (Read-StageJson -Path $nativeEvidenceFiles[0].FullName)
foreach ($exemption in $exemptions) {
    Assert-Stage -Condition (
        -not [string]::IsNullOrWhiteSpace([string]$exemption.providerCommentId) -and
        -not [string]::IsNullOrWhiteSpace([string]$exemption.authorAccountId) -and
        -not [string]::IsNullOrWhiteSpace([string]$exemption.changeId) -and
        -not [string]::IsNullOrWhiteSpace([string]$exemption.fixingCommit)
    ) -Message 'A self-authored exemption lacks its provider and change binding.'
}

Assert-Stage -Condition (
    [int]$entry.assessmentBudget.workerReservations -eq 1
) -Message 'The primary native worker reservation is missing or duplicated.'
Assert-AutoreapproveManagedDispatch `
    -Events $dispatchContext.tool_events -Kind assessment `
    -AssignmentKind primary -Workspace $workspace `
    -SkillRoot (Join-Path $checkout 'skills\ss-autoreapprove') `
    -Executable $utility `
    -PullRequestId $PullRequestId `
    -SnapshotDigest ([string]$entry.inspection.snapshotDigest)

Write-Output "$Kind grading passed."
