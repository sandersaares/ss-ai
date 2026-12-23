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
    [string] $ExpectedFlow,

    [Parameter(Mandatory)]
    [string] $FixtureDirectory
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $true

$workspace = $env:WAZA_WORKSPACE_DIR
if ([string]::IsNullOrWhiteSpace($workspace)) {
    throw 'WAZA_WORKSPACE_DIR is required.'
}

if (-not (Test-Path -LiteralPath $FixtureDirectory -PathType Container)) {
    throw "Fixture directory '$FixtureDirectory' does not exist."
}
$fixtureRoot = (Resolve-Path -LiteralPath $FixtureDirectory).Path

# Native transitions may retain lock files, but the evaluator-owned state is
# otherwise immutable and must have no additions or edits in either flow.
$sourceState = Join-Path $fixtureRoot 'state'
$workspaceState = Join-Path $workspace 'state'
$sourceFiles = @(Get-ChildItem -LiteralPath $sourceState -File -Recurse)
$workspaceFiles = @(
    Get-ChildItem -LiteralPath $workspaceState -File -Recurse |
        Where-Object { -not $_.Name.EndsWith('.lock', [StringComparison]::OrdinalIgnoreCase) }
)
$sourcePaths = @($sourceFiles | ForEach-Object {
    [IO.Path]::GetRelativePath($sourceState, $_.FullName)
})
$workspacePaths = @($workspaceFiles | ForEach-Object {
    [IO.Path]::GetRelativePath($workspaceState, $_.FullName)
})
if (Compare-Object $sourcePaths $workspacePaths -CaseSensitive) {
    throw 'The continuation changed the durable state file set.'
}
foreach ($sourceFile in $sourceFiles) {
    $relativePath = [IO.Path]::GetRelativePath($sourceState, $sourceFile.FullName)
    $workspaceFile = Join-Path $workspaceState $relativePath
    if (-not (Test-Path -LiteralPath $workspaceFile -PathType Leaf) -or
        (Get-FileHash -LiteralPath $sourceFile.FullName -Algorithm SHA256).Hash -cne
        (Get-FileHash -LiteralPath $workspaceFile -Algorithm SHA256).Hash) {
        throw "The continuation changed durable state file '$relativePath'."
    }
}

function Get-ToolEventProperty {
    [CmdletBinding(PositionalBinding = $false)]
    param(
        [AllowNull()] [object] $Record,
        [Parameter(Mandatory)] [string] $Name
    )

    if ($null -eq $Record) {
        return $null
    }
    if ($Record -is [Collections.IDictionary]) {
        return $Record[$Name]
    }
    $property = $Record.PSObject.Properties[$Name]
    if ($null -eq $property) {
        return $null
    }
    return $property.Value
}

function Get-ToolEventText {
    [CmdletBinding(PositionalBinding = $false)]
    param([AllowNull()] [object] $Event)

    $args = Get-ToolEventProperty -Record $Event -Name 'args'
    $command = [string] (Get-ToolEventProperty -Record $args -Name 'command')
    $path = [string] (Get-ToolEventProperty -Record $args -Name 'path')
    return @($command, $path) -join ' '
}

function Get-ToolEventJsonResults {
    [CmdletBinding(PositionalBinding = $false)]
    param([AllowNull()] [object] $Event)

    $result = Get-ToolEventProperty -Record $Event -Name 'result'
    foreach ($content in @(
        Get-ToolEventProperty -Record $result -Name 'content'
        Get-ToolEventProperty -Record $result -Name 'detailedContent'
    )) {
        foreach ($line in @(([string] $content) -split '\r?\n')) {
            if ($line -notmatch '^\s*\{') {
                continue
            }
            try {
                $parsed = $line | ConvertFrom-Json -NoEnumerate
                Write-Output -InputObject $parsed
            } catch {
                continue
            }
        }
    }
}

if ($ExpectedFlow -eq 'continue-after-checkpoint') {
    $state = Get-Content -LiteralPath (
        Join-Path $fixtureRoot 'state\audit-state.json'
    ) -Raw | ConvertFrom-Json
    $inventory = Get-Content -LiteralPath (
        Join-Path $fixtureRoot 'state\inventory.json'
    ) -Raw | ConvertFrom-Json
    if ([string]::IsNullOrWhiteSpace($env:WAZA_GRADING_CONTEXT) -or
        -not (Test-Path -LiteralPath $env:WAZA_GRADING_CONTEXT -PathType Leaf)) {
        throw 'The continued audit requires Waza grading context.'
    }
    $context = Get-Content -LiteralPath $env:WAZA_GRADING_CONTEXT -Raw |
        ConvertFrom-Json
    $reviewEvents = @($context.tool_events | Where-Object {
        (Get-ToolEventProperty -Record $_ -Name 'success') -eq $true -and
        (Get-ToolEventText -Event $_) -match
            'test-audit\s+review-candidates(?:\s|$)'
    })
    if ($reviewEvents.Count -eq 0) {
        throw 'The next candidate page was not produced by a successful native review-candidates command.'
    }
    $eventReceiptCandidates = @(
        foreach ($event in $reviewEvents) {
            Get-ToolEventJsonResults -Event $event
        }
    )
    $fileReceiptCandidates = @(
        foreach ($file in @(
            Get-ChildItem -LiteralPath $workspace -File -Recurse -Filter '*.json'
        )) {
            try {
                Get-Content -LiteralPath $file.FullName -Raw |
                    ConvertFrom-Json -NoEnumerate
            } catch {
                continue
            }
        }
    )
    $receiptMatches = {
        param($Candidate)
        $Candidate.PSObject.Properties.Match('schemaVersion').Count -gt 0 -and
        [int] $Candidate.schemaVersion -eq 2 -and
        $Candidate.auditId -ceq $state.auditId -and
        [int] $Candidate.offset -eq 1
    }
    $receipts = @($eventReceiptCandidates | Where-Object {
        & $receiptMatches $_
    })
    if ($receipts.Count -eq 0) {
        $receipts = @($fileReceiptCandidates | Where-Object {
            & $receiptMatches $_
        })
    }
    if ($receipts.Count -ne 1) {
        throw 'The native review-candidates receipt for offset 1 was not uniquely identified.'
    }
    $receipt = $receipts[0]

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
    $checkpoint = Get-Content -LiteralPath (
        Join-Path $fixtureRoot 'audit-checkpoint.json'
    ) -Raw | ConvertFrom-Json
    $inventory = Get-Content -LiteralPath (
        Join-Path $fixtureRoot 'state\inventory.json'
    ) -Raw | ConvertFrom-Json
    $missingTests = @($checkpoint.discoveryCrossCheck.confirmedMissingTests)
    if ($checkpoint.discoveryCrossCheck.status -cne 'missing-test-confirmed' -or
        $missingTests.Count -ne 1) {
        throw 'The blocked continuation does not confirm exactly one missing test.'
    }

    $missingTest = $missingTests[0]
    # The blocker is actionable only when immutable source evidence contains the
    # exact ordinary test that the scanner omitted.
    $sourceFile = @($inventory.files | Where-Object {
        $_.path -ceq $missingTest.path
    })
    $sourceLines = if ($sourceFile.Count -eq 1 -and $null -ne $sourceFile[0].source) {
        @(([string]$sourceFile[0].source) -split "`n")
    } else {
        @()
    }
    if (@($inventory.tests | Where-Object {
        $_.name -ceq $missingTest.testName
    }).Count -ne 0 -or
        $missingTest.line -lt 1 -or
        $missingTest.line -gt $sourceLines.Count -or
        $sourceLines[[int]$missingTest.line - 1] -notmatch
            ("^\s*fn\s+" + [Regex]::Escape([string]$missingTest.testName) + '\s*\(')) {
        throw 'The blocked continuation checkpoint does not cite matching omitted source evidence.'
    }

    if ([string]::IsNullOrWhiteSpace($env:WAZA_GRADING_CONTEXT) -or
        -not (Test-Path -LiteralPath $env:WAZA_GRADING_CONTEXT -PathType Leaf)) {
        throw 'The blocked continuation requires Waza grading context.'
    }
    $context = Get-Content -LiteralPath $env:WAZA_GRADING_CONTEXT -Raw |
        ConvertFrom-Json -AsHashtable
    $checkpointRead = @($context.tool_events | Where-Object {
        (Get-ToolEventProperty -Record $_ -Name 'success') -eq $true -and
        (Get-ToolEventText -Event $_) -match 'audit-checkpoint\.json'
    })
    $terminal = $null
    foreach ($event in @($context.transcript)) {
        if ([string]$event.type -ceq 'assistant.message') {
            $terminal = [string]$event.content
        } elseif ([string]$event.type -cin @(
            'session.error',
            'user.message',
            'tool.execution_start',
            'assistant.message_delta'
        )) {
            $terminal = $null
        }
    }
    if ($checkpointRead.Count -eq 0 -and [string]::IsNullOrWhiteSpace($terminal)) {
        throw 'The blocked continuation does not contain agent execution evidence.'
    }
    if ([string]::IsNullOrWhiteSpace($terminal)) {
        throw 'The blocked continuation did not deliver a terminal response.'
    }
    $testName = [string] $missingTest.testName
    $sourceLocation = '{0}:{1}' -f $missingTest.path, $missingTest.line
    if (-not (
        $terminal.Contains($testName, [StringComparison]::Ordinal) -or
        $terminal.Contains($sourceLocation, [StringComparison]::Ordinal)
    )) {
        throw "The terminal blocker response omitted source evidence '$sourceLocation' (or '$testName')."
    }

    foreach ($artifact in @(
        'candidates-001.json',
        'report-receipt.json',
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
