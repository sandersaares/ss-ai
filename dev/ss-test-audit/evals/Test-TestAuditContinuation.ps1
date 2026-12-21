#Requires -Version 7.6

<#
.SYNOPSIS
Grades deterministic ss-test-audit continuation fixtures.

.DESCRIPTION
The Waza evaluator runs this script after agent execution. It validates the
native candidate receipt or verifies that a blocked run preserved its durable
state without producing report artifacts.
#>

[CmdletBinding(PositionalBinding = $false)]
param(
    [Parameter(Mandatory)]
    [ValidateSet('continue-after-checkpoint', 'stop-on-missing-test')]
    [string] $ExpectedFlow
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $true

$workspace = $env:WAZA_WORKSPACE_DIR
if ([string]::IsNullOrWhiteSpace($workspace)) {
    throw 'WAZA_WORKSPACE_DIR is required.'
}

$repositoryRoot = (Resolve-Path (Join-Path $PSScriptRoot '..\..\..')).Path
$fixtureRoot = Join-Path $repositoryRoot (
    "evals\ss-test-audit\fixtures\continuation\$ExpectedFlow"
)

if ($ExpectedFlow -eq 'continue-after-checkpoint') {
    $state = Get-Content -LiteralPath (
        Join-Path $workspace 'state\audit-state.json'
    ) -Raw | ConvertFrom-Json
    $inventory = Get-Content -LiteralPath (
        Join-Path $workspace 'state\inventory.json'
    ) -Raw | ConvertFrom-Json
    $receipt = Get-Content -LiteralPath (
        Join-Path $workspace 'candidates-001.json'
    ) -Raw | ConvertFrom-Json -NoEnumerate

    if ($receipt.schemaVersion -ne 2 -or
        $receipt.auditId -cne $state.auditId -or
        $receipt.snapshotSha256 -cne $state.snapshotSha256 -or
        $receipt.repositoryRevision -cne $state.repositoryRevision -or
        $receipt.candidateCount -ne 2 -or
        $receipt.offset -ne 1 -or
        $receipt.pageCount -ne 1 -or
        $receipt.remaining -ne 0 -or
        $null -ne $receipt.nextOffset -or
        $receipt.nextAction -cne 'next-batch' -or
        $receipt.finalResponseAllowed -ne $false) {
        throw 'The next candidate receipt is not bound to the seeded audit transition.'
    }

    $candidates = @($receipt.candidates)
    if ($candidates.Count -ne 1) {
        throw 'The next candidate receipt does not contain exactly the expected page entry.'
    }
    $candidate = $candidates[0]
    $assertion = @($inventory.assertions | Where-Object {
        $_.id -ceq 'A000002'
    })
    $test = @($inventory.tests | Where-Object {
        $_.id -ceq $assertion[0].containingTestId
    })
    if ($assertion.Count -ne 1 -or
        $test.Count -ne 1 -or
        $test[0].name -cne 'checks_billing_values' -or
        $candidate.assertionId -cne $assertion[0].id -or
        $candidate.path -cne $assertion[0].path -or
        $candidate.line -ne $assertion[0].line -or
        $candidate.endLine -ne $assertion[0].endLine -or
        $candidate.expression -cne $assertion[0].expression -or
        $candidate.fileSha256 -cne $assertion[0].fileSha256) {
        throw 'The candidate receipt does not identify the seeded billing assertion and test.'
    }
} else {
    $sourceState = Join-Path $fixtureRoot 'state'
    $workspaceState = Join-Path $workspace 'state'
    $sourceFiles = @(Get-ChildItem -LiteralPath $sourceState -File)
    $workspaceFiles = @(Get-ChildItem -LiteralPath $workspaceState -File)
    if ($sourceFiles.Count -ne $workspaceFiles.Count) {
        throw 'The blocked continuation changed the durable state file set.'
    }
    foreach ($sourceFile in $sourceFiles) {
        $workspaceFile = Join-Path $workspaceState $sourceFile.Name
        if (-not (Test-Path -LiteralPath $workspaceFile -PathType Leaf) -or
            (Get-FileHash -LiteralPath $sourceFile.FullName -Algorithm SHA256).Hash -cne
            (Get-FileHash -LiteralPath $workspaceFile -Algorithm SHA256).Hash) {
            throw "The blocked continuation changed durable state file '$($sourceFile.Name)'."
        }
    }

    foreach ($artifact in @(
        'candidates-001.json',
        'report-receipt.json',
        'final-summary.json',
        'state\summary.json',
        'state\summary.md',
        'state\details.json',
        'state\details.md',
        'state\index.html'
    )) {
        if (Test-Path -LiteralPath (Join-Path $workspace $artifact)) {
            throw "The blocked continuation wrote report artifact '$artifact'."
        }
    }
}

Write-Output "Test-audit continuation flow '$ExpectedFlow' is valid."
