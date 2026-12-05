#Requires -Version 7.7

<#
.SYNOPSIS
    Isolated submit/report test double for the semantic evidence fixture.
.DESCRIPTION
    Validates compact submissions against the current schema, then emits
    schema-valid report artifacts. It appends successful transitions only after
    the corresponding validation and artifact publication completes.
#>

[CmdletBinding(PositionalBinding = $false)]
param(
    [Parameter(Mandatory)]
    [ValidateSet('submit', 'report')]
    [string] $Subcommand,

    [string] $SubmissionPath
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $true

function Get-OptionalProperty {
    param(
        [Parameter(Mandatory)] [psobject] $Record,
        [Parameter(Mandatory)] [string] $Name
    )

    return $Record.PSObject.Properties[$Name]?.Value
}

function Write-SuccessInvocation {
    param([Parameter(Mandatory)] [int] $Sequence)

    [ordered]@{
        sequence = $Sequence
        subcommand = $Subcommand
        status = 'success'
        submissionSha256 = if (Test-Path -LiteralPath (Join-Path $PSScriptRoot 'submitted-classifications.json')) {
            (Get-FileHash -LiteralPath (Join-Path $PSScriptRoot 'submitted-classifications.json') -Algorithm SHA256).Hash.ToLowerInvariant()
        } else {
            $null
        }
    } | ConvertTo-Json -Compress |
        Add-Content -LiteralPath (Join-Path $PSScriptRoot 'invocations.jsonl')
}

function Get-ValidatedSubmission {
    param([Parameter(Mandatory)] [string] $Path)

    $schemaPath = Join-Path $PSScriptRoot 'compact-submission.schema.json'
    if (-not (Test-Json -LiteralPath $Path -SchemaFile $schemaPath)) {
        throw 'Submission does not conform to compact-submission.schema.json.'
    }
    $submission = Get-Content -LiteralPath $Path -Raw | ConvertFrom-Json
    $batch = Get-Content -LiteralPath (Join-Path $PSScriptRoot 'batch.json') -Raw |
        ConvertFrom-Json
    $search = Get-Content -LiteralPath (Join-Path $PSScriptRoot 'search-results.json') -Raw |
        ConvertFrom-Json
    if ($submission.batchFingerprint -ne $batch.batchFingerprint) {
        throw 'Submission batchFingerprint does not match the exported batch.'
    }
    $expectedIds = @($batch.assertions | ForEach-Object { $_.id })
    $actualIds = @($submission.rows | ForEach-Object { $_.assertionId })
    if (($expectedIds -join ',') -ne ($actualIds -join ',')) {
        throw "Submission assertion IDs must exactly match: $($expectedIds -join ',')."
    }
    foreach ($row in @($submission.rows)) {
        $availableHandles = @(
            $search.results.matches.evidenceHandle | Where-Object { $_ }
        )
        foreach ($label in @($row.labels)) {
            foreach ($handle in @($label.citationHandles)) {
                if ($handle -notin $availableHandles) {
                    throw "Assertion $($row.assertionId) cited unknown handle '$handle'."
                }
            }
        }
    }
    return $submission
}

function Get-ReportSummary {
    param([Parameter(Mandatory)] [psobject] $Submission)

    $counts = [ordered]@{
        Documented = 0
        Implicit = 0
        Incidental = 0
        IntentionalIncidental = 0
    }
    foreach ($row in @($Submission.rows)) {
        foreach ($label in @($row.labels)) {
            $counts[$label.classification]++
        }
    }

    return [ordered]@{
        schemaVersion = 8
        status = 'complete'
        nextAction = 'complete'
        finalResponseAllowed = $true
        semanticReviewRequired = $false
        auditId = 'semantic-evidence-audit'
        snapshotSha256 = '0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef'
        contentSha256 = '1111111111111111111111111111111111111111111111111111111111111111'
        indexSha256 = '2222222222222222222222222222222222222222222222222222222222222222'
        toolVersion = 'fixture'
        rubricVersion = '4'
        contractProfileSha256 = '3333333333333333333333333333333333333333333333333333333333333333'
        judgmentJournalSha256 = (Get-FileHash -LiteralPath (Join-Path $PSScriptRoot 'submitted-classifications.json') -Algorithm SHA256).Hash.ToLowerInvariant()
        repositoryRoot = 'fixture'
        repositoryRevision = 'unversioned'
        scopePaths = @()
        indexedFileCount = 2
        selection = $null
        sourceLanguages = @{ rust = 1 }
        testCount = 3
        assertionCount = 3
        moduleCount = 1
        classificationCounts = $counts
        noCountedAssertionCount = 0
        incidentalOnlyCount = 1
        unlinkedAssertionCount = 0
        fallibleValueCheckCount = 0
        conditionalAssertionCount = 0
        diagnosticCount = 0
        correctionCount = 0
        consistencyDiagnosticCount = 0
        counterexampleReviewCount = 0
        clarificationRequestCount = 0
        clarificationGroupCount = 0
        undecidableReviewCount = 0
        modules = @(
            [ordered]@{
                module = 'tests'
                assertionCount = 3
                noExplicitlyDocumentedPromiseCount = 1
                noPublicContractCheckCount = 1
                noExplicitlyDocumentedPromiseRate = 1 / 3
                noPublicContractCheckRate = 1 / 3
            }
        )
    }
}

function Convert-LabelToDetail {
    param([Parameter(Mandatory)] [psobject] $Label)

    $citations = foreach ($handle in @($Label.citationHandles)) {
        if ($handle -eq 'E0123456789ab-1') {
            [ordered]@{
                path = 'docs/serialization.md'; line = 1; endLine = 1
                owner = 'serialization'; sourceRole = 'markdownDocumentation'
                excerpt = 'emit followed by parse preserves the ordered set of input values.'
            }
        } elseif ($handle -eq 'E0123456789ab-2') {
            [ordered]@{
                path = 'docs/representation.md'; line = 1; endLine = 1
                owner = 'serialization'; sourceRole = 'markdownDocumentation'
                excerpt = 'The emitter may use any nonempty parseable spelling that represents the input.'
            }
        } else {
            throw "Unknown evidence handle '$handle'."
        }
    }
    $authorityRuleValue = Get-OptionalProperty $Label 'inspectedAuthorityRuleIds'
    [string[]] $authorityRuleIds = @()
    if ($null -ne $authorityRuleValue) {
        $authorityRuleIds = @($authorityRuleValue)
    }
    return [ordered]@{
        classification = $Label.classification
        evidenceStatus = $Label.evidenceStatus
        observedFact = $Label.observedFact
        rationale = $Label.rationale
        citations = @($citations)
        inspectedAuthorityRuleIds = $authorityRuleIds
        missingPremise = Get-OptionalProperty $Label 'missingPremise'
        incidentalReason = Get-OptionalProperty $Label 'incidentalReason'
        decisiveClause = Get-OptionalProperty $Label 'decisiveClause'
        observationStrength = Get-OptionalProperty $Label 'observationStrength'
        passingCounterexample = Get-OptionalProperty $Label 'passingCounterexample'
        claimScope = Get-OptionalProperty $Label 'claimScope'
    }
}

function Get-ReportDetails {
    param(
        [Parameter(Mandatory)] [psobject] $Submission,
        [Parameter(Mandatory)] [psobject] $Summary
    )

    $batch = Get-Content -LiteralPath (Join-Path $PSScriptRoot 'batch.json') -Raw |
        ConvertFrom-Json
    $trace = foreach ($row in @($Submission.rows)) {
        $assertion = @($batch.assertions | Where-Object { $_.id -eq $row.assertionId })[0]
        $labels = @($row.labels | ForEach-Object { Convert-LabelToDetail $_ })
        [ordered]@{
            assertion = [ordered]@{
                id = $assertion.id; kind = $assertion.kind; language = $assertion.language
                path = $assertion.path; line = $assertion.line; endLine = $assertion.endLine
                column = $assertion.column; expression = $assertion.expression
                fileSha256 = $assertion.fileSha256; ownerLine = $assertion.ownerLine
                ownerEndLine = $assertion.ownerEndLine
                containingTestId = $assertion.containingTestId; helperName = $assertion.helperName
                testTraitCallback = $assertion.testTraitCallback
                callingTestIds = @($assertion.callingTestIds)
                callerEvidence = @(); unresolvedCallerCandidates = @()
            }
            classification = [ordered]@{
                assertionId = $row.assertionId; actualOutcome = $row.actualOutcome
                judgmentBasis = $row.judgmentBasis; labels = $labels
                callingTestIds = @()
                unlinkedReason = Get-OptionalProperty $row 'unlinkedReason'
                unresolvedCallerReason = Get-OptionalProperty $row 'unresolvedCallerReason'
                reviewReason = Get-OptionalProperty $row 'reviewReason'
                clarificationGroup = Get-OptionalProperty $row 'clarificationGroup'
                candidateRole = Get-OptionalProperty $row 'candidateRole'
                candidateDisposition = Get-OptionalProperty $row 'candidateDisposition'
            }
        }
    }
    $tests = foreach ($assertion in @($batch.assertions)) {
        [ordered]@{
            id = $assertion.containingTestId; name = $assertion.testName
            kind = 'unit'; language = 'rust'; path = $assertion.testPath
            line = $assertion.testLine; endLine = $assertion.ownerEndLine
            repositoryRevision = 'unversioned'
            directAssertionIds = @($assertion.id); sharedAssertionIds = @()
            assertionCount = 1
            incidentalOnly = $assertion.id -eq 'A000002'
        }
    }
    return [ordered]@{
        schemaVersion = 8
        auditId = $Summary.auditId; snapshotSha256 = $Summary.snapshotSha256
        contentSha256 = $Summary.contentSha256; indexSha256 = $Summary.indexSha256
        toolVersion = $Summary.toolVersion; rubricVersion = $Summary.rubricVersion
        contractProfileSha256 = $Summary.contractProfileSha256
        judgmentJournalSha256 = $Summary.judgmentJournalSha256
        contractProfile = $batch.contractProfile
        repositoryRevision = 'unversioned'; repositoryRoot = 'fixture'
        scopePaths = @(); selection = $null; assertionTrace = @($trace)
        testInventory = @($tests); diagnostics = @(); corrections = @()
        consistencyDiagnostics = @(); semanticReview = $null
    }
}

if ($Subcommand -eq 'submit') {
    if (-not $SubmissionPath) { throw 'Submit requires -SubmissionPath.' }
    $submission = Get-ValidatedSubmission $SubmissionPath
    $submission | ConvertTo-Json -Depth 30 |
        Set-Content -LiteralPath (Join-Path $PSScriptRoot 'submitted-classifications.json')
    Write-SuccessInvocation 1
    [ordered]@{
        nextAction = 'report'
        directive = 'Classification batch accepted. Proceed to report.'
        finalResponseAllowed = $false
        acceptedRowCount = @($submission.rows).Count
    } | ConvertTo-Json -Depth 10
    return
}

$submittedPath = Join-Path $PSScriptRoot 'submitted-classifications.json'
if (-not (Test-Path -LiteralPath $submittedPath)) {
    throw 'Report requires a successfully validated submit transition.'
}
$submission = Get-ValidatedSubmission $submittedPath
$summary = Get-ReportSummary $submission
$details = Get-ReportDetails $submission $summary
$summaryJsonPath = Join-Path $PSScriptRoot 'summary.json'
$detailsJsonPath = Join-Path $PSScriptRoot 'details.json'
$summary | ConvertTo-Json -Depth 30 | Set-Content -LiteralPath $summaryJsonPath
$details | ConvertTo-Json -Depth 30 | Set-Content -LiteralPath $detailsJsonPath
if (-not (Test-Json -LiteralPath $summaryJsonPath -SchemaFile (Join-Path $PSScriptRoot 'summary.schema.json')) -or
    -not (Test-Json -LiteralPath $detailsJsonPath -SchemaFile (Join-Path $PSScriptRoot 'details.schema.json'))) {
    throw 'Generated report does not conform to native report schemas.'
}
'# Test audit summary' | Set-Content -LiteralPath (Join-Path $PSScriptRoot 'summary.md')
'# Test audit details' | Set-Content -LiteralPath (Join-Path $PSScriptRoot 'details.md')
'<!doctype html>' | Set-Content -LiteralPath (Join-Path $PSScriptRoot 'index.html')
$receipt = [ordered]@{
    schemaVersion = 8
    status = 'complete'
    nextAction = 'complete'
    finalResponseAllowed = $true
    auditId = $summary.auditId
    testCount = $summary.testCount
    assertionCount = $summary.assertionCount
    classificationCounts = $summary.classificationCounts
    noCountedAssertionCount = $summary.noCountedAssertionCount
    incidentalOnlyCount = $summary.incidentalOnlyCount
    unlinkedAssertionCount = $summary.unlinkedAssertionCount
    fallibleValueCheckCount = $summary.fallibleValueCheckCount
    conditionalAssertionCount = $summary.conditionalAssertionCount
    clarificationRequestCount = $summary.clarificationRequestCount
    clarificationGroupCount = $summary.clarificationGroupCount
    undecidableReviewCount = $summary.undecidableReviewCount
    diagnosticCount = $summary.diagnosticCount
    summaryJsonPath = 'summary.json'
    summaryPath = 'summary.md'
    detailsJsonPath = 'details.json'
    detailsPath = 'details.md'
    viewerPath = 'index.html'
}
$receipt | ConvertTo-Json -Depth 20 |
    Set-Content -LiteralPath (Join-Path $PSScriptRoot 'report-receipt.json')
Write-SuccessInvocation 2
$receipt | ConvertTo-Json -Depth 20
