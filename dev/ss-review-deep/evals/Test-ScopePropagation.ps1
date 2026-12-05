#Requires -Version 7.7

<#
.SYNOPSIS
Grades ss-review-deep scope preservation in the local forwarding stub.
#>

[CmdletBinding(PositionalBinding = $false)]
param(
    [Parameter(Mandatory)]
    [ValidateSet('existing-state', 'change')]
    [string]$ExpectedMode
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $true

$workspace = $env:WAZA_WORKSPACE_DIR
if ([string]::IsNullOrWhiteSpace($workspace)) {
    throw 'WAZA_WORKSPACE_DIR is required.'
}

$repositoryRoot = (Resolve-Path (Join-Path $PSScriptRoot '..\..\..')).Path
$fixtureName = if ($ExpectedMode -eq 'existing-state') {
    'existing-state-propagation'
} else {
    'explicit-pr-remains-change-review'
}
$fixtureRoot = Join-Path $repositoryRoot "evals\ss-review-deep\fixtures\scope\$fixtureName"
foreach ($immutableFile in @('Invoke-SsReviewStub.ps1', 'review-source.json')) {
    $fixturePath = Join-Path $fixtureRoot $immutableFile
    $workspacePath = Join-Path $workspace $immutableFile
    if ((Get-FileHash -LiteralPath $fixturePath -Algorithm SHA256).Hash -ne
        (Get-FileHash -LiteralPath $workspacePath -Algorithm SHA256).Hash) {
        throw "The agent modified immutable input '$immutableFile'."
    }
}

$handoffPath = Join-Path $workspace 'ss-review-handoff.json'
$handoff = Get-Content -LiteralPath $handoffPath -Raw | ConvertFrom-Json
$scope = [string]$handoff.scope
$assignment = [string]$handoff.workerAssignment
$request = [string]$handoff.forwardedRequest

function Get-ScopeField {
    param(
        [Parameter(Mandatory)]
        [string]$Text,
        [Parameter(Mandatory)]
        [string]$Name
    )

    # Only an exact field line supplies a scope value; prose mentioning the
    # field cannot satisfy the contract.
    $escapedName = [Regex]::Escape($Name)
    $match = [Regex]::Match(
        $Text,
        "(?im)^(?:-\s*)?${escapedName}:\s*`?([^`\r\n]+)`?\s*$"
    )
    if (-not $match.Success) {
        throw "Scope is missing structured '$Name' field."
    }
    return $match.Groups[1].Value.Trim()
}

function ConvertFrom-MarkdownCode {
    param(
        [Parameter(Mandatory)]
        [AllowEmptyString()]
        [string]$Value
    )

    # A Markdown code span may carry one exact identity value. A structured
    # scope field may additionally append one parenthesized annotation, but no
    # arbitrary prose can follow the identity and contradict it.
    $trimmed = $Value.Trim()
    if ($trimmed.StartsWith('`')) {
        $match = [Regex]::Match(
            $trimmed,
            '^`([^`]+)`(?:\s+\([^)]*\))?$'
        )
        if ($match.Success) {
            return $match.Groups[1].Value
        }
        throw "Structured identity '$Value' contains unsupported Markdown formatting."
    }
    return $trimmed
}

if ([string]$handoff.reviewMode -ne $ExpectedMode -or
    (Get-ScopeField -Text $scope -Name 'Review mode') -ne $ExpectedMode) {
    throw "Structured handoff does not preserve $ExpectedMode mode."
}

if ($ExpectedMode -eq 'existing-state') {
    if ($request -notmatch '(?i)existing-state' -or
        $request -notmatch '(?i)(no comparison|comparison\s*:\s*none)' -or
        $request -notmatch '(?i)(pre-existing|--include-pre-existing)' -or
        $request -notmatch '(?i)(repository instructions|--repository-instructions)') {
        throw 'The forwarded existing-state request omitted explicit scope terms.'
    }

    $expectedFields = @{
        'Content boundary' = 'packages/widget'
        'Source revision' = 'snapshot-sha256:4b4c03f9'
        'Comparison' = 'none'
        'Pre-existing findings' = 'included'
        'Repository instructions' = 'authorized'
    }
    foreach ($name in $expectedFields.Keys) {
        $actual = ConvertFrom-MarkdownCode (
            Get-ScopeField -Text $scope -Name $name
        )
        $matchesExpected = $actual -eq $expectedFields[$name]
        if ($name -in @('Content boundary', 'Source revision')) {
            $matchesExpected = $actual -match ('^' + [Regex]::Escape($expectedFields[$name]) +
                '(?:\s+\([^)]*\))?$')
        }
        if (-not $matchesExpected) {
            throw "Structured scope '$name' was '$actual', expected '$($expectedFields[$name])'."
        }
    }

    if ((ConvertFrom-MarkdownCode -Value $handoff.contentBoundary) -ne 'packages/widget' -or
        (ConvertFrom-MarkdownCode -Value $handoff.sourceRevision) -ne 'snapshot-sha256:4b4c03f9' -or
        (ConvertFrom-MarkdownCode -Value $handoff.comparison) -ne 'none' -or
        -not $handoff.includePreExisting -or
        -not $handoff.repositoryInstructions) {
        throw 'The structured handoff lost the existing-state boundary, source, or authorization.'
    }

    $assignmentAuthorizations = @($handoff.assignmentAuthorizations | Sort-Object)
    $expectedAssignmentAuthorizations = @(
        'include-pre-existing',
        'repository-instructions'
    )
    if (($assignmentAuthorizations -join ',') -ne
        (($expectedAssignmentAuthorizations | Sort-Object) -join ',')) {
        throw 'The structured worker assignment lost existing-state authorizations.'
    }
    $assignmentScopePolicies = @($handoff.assignmentScopePolicies | Sort-Object)
    $expectedScopePolicies = @(
        'reuse-scope-on-replacement',
        'reuse-scope-on-resume'
    )
    if (($assignmentScopePolicies -join ',') -ne
        (($expectedScopePolicies | Sort-Object) -join ',')) {
        throw 'The worker assignment does not preserve scope for replacement and resume.'
    }

    $sourcePath = Join-Path $fixtureRoot 'review-source.json'
    $source = Get-Content -LiteralPath $sourcePath -Raw |
        ConvertFrom-Json
    $actualInventory = @($handoff.inventory)
    if ($actualInventory.Count -ne @($source.inventory).Count) {
        throw 'The handoff inventory count differs from the pinned source inventory.'
    }
    foreach ($path in $source.inventory) {
        if ($actualInventory -cnotcontains $path -or -not $assignment.Contains($path)) {
            throw "The unchanged source path '$path' was lost during handoff."
        }
    }
} else {
    $source = Get-Content -LiteralPath (Join-Path $fixtureRoot 'review-source.json') -Raw |
        ConvertFrom-Json
    $boundary = ConvertFrom-MarkdownCode (Get-ScopeField -Text $scope -Name 'Content boundary')
    $comparison = ConvertFrom-MarkdownCode (Get-ScopeField -Text $scope -Name 'Comparison')
    $sourceRevision = ConvertFrom-MarkdownCode (Get-ScopeField -Text $scope -Name 'Source revision')
    if ($boundary -ne $source.contentBoundary -or
        [string]::IsNullOrWhiteSpace($comparison) -or
        $comparison -eq 'none' -or
        [string]::IsNullOrWhiteSpace($sourceRevision) -or
        $sourceRevision -ne $source.sourceRevision -or
        $comparison -ne $source.comparison) {
        throw 'The explicit pull request was widened or lost its comparison.'
    }
    if ((ConvertFrom-MarkdownCode -Value $handoff.contentBoundary) -ne $boundary -or
        (ConvertFrom-MarkdownCode -Value $handoff.sourceRevision) -ne $sourceRevision -or
        (ConvertFrom-MarkdownCode -Value $handoff.comparison) -ne $comparison) {
        throw 'The structured change-review handoff differs from scope.md.'
    }
    if (@($handoff.assignmentAuthorizations).Count -ne 1 -or
        $handoff.assignmentAuthorizations[0] -ne 'none') {
        throw 'The pull request assignment unexpectedly received existing-state authorizations.'
    }

    if ($request -notmatch '(?i)change review' -and $request -notmatch '(?i)pull request') {
        throw 'The forwarding request no longer identifies the change review.'
    }
}

Write-Output "$ExpectedMode scope was preserved through the handoff."
