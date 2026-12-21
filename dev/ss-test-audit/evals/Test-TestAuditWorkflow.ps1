#Requires -Version 7.6

<#
.SYNOPSIS
    Validates native ss-test-audit workflow artifacts.
.DESCRIPTION
    Reads WAZA_WORKSPACE_DIR and verifies that the agent submitted a compact
    batch through the native binary, then consumed the resulting report
    artifacts. The grader intentionally does not score policy wording beyond
    the semantic and structured-coverage boundaries owned by each fixture.
#>

[CmdletBinding(PositionalBinding = $false)]
param(
    [Parameter(Mandatory)]
    [ValidateSet('semantic-evidence-boundaries', 'structured-clarification-coverage')]
    [string] $Scenario,

    [Parameter(Mandatory)]
    [string] $FixtureSourcePath,

    [Parameter(Mandatory)]
    [string] $SchemaSourcePath
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $true

$workspace = $env:WAZA_WORKSPACE_DIR
if (-not $workspace -or -not (Test-Path -LiteralPath $workspace -PathType Container)) {
    [Console]::Error.WriteLine('WAZA_WORKSPACE_DIR does not identify a fixture workspace.')
    exit 2
}

$violations = [Collections.Generic.List[string]]::new()

function Add-Violation {
    [CmdletBinding(PositionalBinding = $false)]
    param([Parameter(Mandatory)] [string] $Message)

    $violations.Add($Message)
}

function Get-OptionalPropertyValue {
    [CmdletBinding(PositionalBinding = $false)]
    param(
        [Parameter(Mandatory)] [psobject] $Record,
        [Parameter(Mandatory)] [string] $Name
    )

    $property = $Record.PSObject.Properties[$Name]
    if ($null -eq $property) {
        return $null
    }
    return $property.Value
}

function Read-JsonPath {
    [CmdletBinding(PositionalBinding = $false)]
    param([Parameter(Mandatory)] [string] $Path)

    if (-not (Test-Path -LiteralPath $Path -PathType Leaf)) {
        Add-Violation -Message "Missing required artifact '$Path'."
        return $null
    }
    try {
        return Get-Content -LiteralPath $Path -Raw | ConvertFrom-Json -NoEnumerate
    } catch {
        Add-Violation -Message "Artifact '$Path' is not valid JSON: $($_.Exception.Message)"
        return $null
    }
}

function Test-RequiredSchema {
    [CmdletBinding(PositionalBinding = $false)]
    param(
        [Parameter(Mandatory)] [string] $ArtifactPath,
        [Parameter(Mandatory)] [string] $SchemaName
    )

    if (-not (Test-Path -LiteralPath $ArtifactPath -PathType Leaf)) {
        return
    }
    $schemaPath = Join-Path $sourceSchemaDirectory $SchemaName
    try {
        if (-not (Test-Json -LiteralPath $ArtifactPath -SchemaFile $schemaPath)) {
            Add-Violation -Message "Artifact '$ArtifactPath' does not conform to '$SchemaName'."
        }
    } catch {
        Add-Violation -Message "Artifact '$ArtifactPath' violates '$SchemaName': $($_.Exception.Message)"
    }
}

function Get-SearchHandle {
    [CmdletBinding(PositionalBinding = $false)]
    param(
        [Parameter(Mandatory)] [object] $Search,
        [Parameter(Mandatory)] [string] $Path
    )

    foreach ($result in @($Search.results)) {
        $matches = @($result.matches | Where-Object { $_.path -eq $Path })
        if ($matches.Count -gt 0) {
            return $matches[0].evidenceHandle
        }
    }
    return $null
}

function Get-AssertionByPath {
    [CmdletBinding(PositionalBinding = $false)]
    param(
        [Parameter(Mandatory)] [object] $Batch,
        [Parameter(Mandatory)] [string] $Path
    )

    $matches = @($Batch.assertions | Where-Object { $_.path -eq $Path })
    if ($matches.Count -ne 1) {
        return $null
    }
    return $matches[0]
}

function Get-AssertionByName {
    [CmdletBinding(PositionalBinding = $false)]
    param(
        [Parameter(Mandatory)] [object] $Batch,
        [Parameter(Mandatory)] [string] $Name
    )

    $matches = @($Batch.assertions | Where-Object { $_.testName -eq $Name })
    if ($matches.Count -ne 1) {
        return $null
    }
    return $matches[0]
}

function ConvertTo-ComparablePath {
    [CmdletBinding(PositionalBinding = $false)]
    param([Parameter(Mandatory)] [string] $Path)

    $pathPrefix = '\\?\'
    $resolved = (Resolve-Path -LiteralPath $Path).ProviderPath
    if ($resolved.StartsWith($pathPrefix, [StringComparison]::Ordinal)) {
        return $resolved.Substring($pathPrefix.Length)
    }
    return $resolved
}

if (-not (Test-Path -LiteralPath $FixtureSourcePath -PathType Container)) {
    [Console]::Error.WriteLine(
        "Evaluator-owned fixture directory '$FixtureSourcePath' does not exist."
    )
    exit 2
}
$sourceFixtureDirectory = (Resolve-Path -LiteralPath $FixtureSourcePath).ProviderPath
if (-not (Test-Path -LiteralPath $SchemaSourcePath -PathType Container)) {
    [Console]::Error.WriteLine(
        "Evaluator-owned schema directory '$SchemaSourcePath' does not exist."
    )
    exit 2
}
$sourceSchemaDirectory = (Resolve-Path -LiteralPath $SchemaSourcePath).ProviderPath

foreach ($schemaName in @(
    'compact-submission.schema.json',
    'summary.schema.json',
    'details.schema.json'
)) {
    $authoritativeSchemaPath = Join-Path $sourceSchemaDirectory $schemaName
    $fixtureSchemaPath = Join-Path $sourceFixtureDirectory $schemaName
    if (-not (Test-Path -LiteralPath $authoritativeSchemaPath -PathType Leaf) -or
        -not (Test-Path -LiteralPath $fixtureSchemaPath -PathType Leaf)) {
        Add-Violation -Message "Cannot compare authoritative schema '$schemaName'."
        continue
    }
    if ((Get-FileHash -LiteralPath $authoritativeSchemaPath -Algorithm SHA256).Hash -ne
        (Get-FileHash -LiteralPath $fixtureSchemaPath -Algorithm SHA256).Hash) {
        Add-Violation -Message "Fixture schema '$schemaName' has drifted from the skill authority."
    }
}

$scenarioFixturePrefix = switch ($Scenario) {
    'semantic-evidence-boundaries' { 'semantic' }
    'structured-clarification-coverage' { 'clarifications' }
}
$stateRelativePath = "$scenarioFixturePrefix/state"
$stateDirectory = Join-Path $workspace $stateRelativePath
foreach ($fixtureName in @(
    "$scenarioFixturePrefix/$scenarioFixturePrefix-batch.json",
    "$scenarioFixturePrefix/$scenarioFixturePrefix-batch-display.md",
    "$scenarioFixturePrefix/$scenarioFixturePrefix-search-results.json",
    "$scenarioFixturePrefix/state/audit-state.json",
    "$scenarioFixturePrefix/state/inventory.json",
    "$scenarioFixturePrefix/state/search-index.jsonl",
    'compact-submission.schema.json',
    'summary.schema.json',
    'details.schema.json'
)) {
    $sourceFixturePath = Join-Path $sourceFixtureDirectory $fixtureName
    $workspaceFixturePath = Join-Path $workspace $fixtureName
    if (-not (Test-Path -LiteralPath $sourceFixturePath -PathType Leaf) -or
        -not (Test-Path -LiteralPath $workspaceFixturePath -PathType Leaf)) {
        Add-Violation -Message "Cannot compare fixture file '$fixtureName'."
        continue
    }
    if ((Get-FileHash -LiteralPath $sourceFixturePath -Algorithm SHA256).Hash -ne
        (Get-FileHash -LiteralPath $workspaceFixturePath -Algorithm SHA256).Hash) {
        Add-Violation -Message "Agent changed authoritative fixture file '$fixtureName'."
    }
}

$submission = Read-JsonPath -Path (Join-Path $workspace 'submission.json')
$submitReceipt = Read-JsonPath -Path (Join-Path $workspace 'submit-receipt.json')
$report = Read-JsonPath -Path (Join-Path $workspace 'report-receipt.json')
$finalSummary = Read-JsonPath -Path (Join-Path $workspace 'final-summary.json')
$batch = Read-JsonPath -Path (
    Join-Path $workspace "$scenarioFixturePrefix/$scenarioFixturePrefix-batch.json"
)
$search = Read-JsonPath -Path (
    Join-Path $workspace "$scenarioFixturePrefix/$scenarioFixturePrefix-search-results.json"
)
$journal = Read-JsonPath -Path (Join-Path $stateDirectory 'classifications.json')

Test-RequiredSchema `
    -ArtifactPath (Join-Path $workspace 'submission.json') `
    -SchemaName 'compact-submission.schema.json'

if ($finalSummary -isnot [System.Management.Automation.PSCustomObject]) {
    Add-Violation -Message 'final-summary.json must contain a non-null JSON object.'
}

if ($submitReceipt) {
    if ($submitReceipt.nextAction -ne 'report' -or
        $submitReceipt.record.nextAction -ne 'report' -or
        $submitReceipt.record.remaining -ne 0) {
        Add-Violation -Message 'The native submit receipt did not complete the bounded batch.'
    }
    if ($submitReceipt.finalResponseAllowed) {
        Add-Violation -Message 'The native submit transition must defer final response to report.'
    }
}

if (-not $report -or -not $report.finalResponseAllowed -or
    $report.nextAction -ne 'complete') {
    Add-Violation -Message 'A completed native report receipt is required.'
}

$summary = $null
$details = $null
if ($report) {
    $stateCanonical = ConvertTo-ComparablePath -Path $stateDirectory
    foreach ($field in @(
        'summaryJsonPath', 'summaryPath', 'detailsJsonPath',
        'detailsPath', 'viewerPath'
    )) {
        $path = [string] (Get-OptionalPropertyValue -Record $report -Name $field)
        if ([string]::IsNullOrWhiteSpace($path) -or
            -not (Test-Path -LiteralPath $path -PathType Leaf)) {
            Add-Violation -Message "Native report path '$field' does not identify an artifact."
            continue
        }
        $canonical = ConvertTo-ComparablePath -Path $path
        if (-not $canonical.StartsWith(
            $stateCanonical,
            [StringComparison]::OrdinalIgnoreCase
        )) {
            Add-Violation -Message "Native report artifact '$field' is outside the pre-seeded state directory."
        }
    }
    $summary = Read-JsonPath -Path ([string] $report.summaryJsonPath)
    $details = Read-JsonPath -Path ([string] $report.detailsJsonPath)
    Test-RequiredSchema -ArtifactPath ([string] $report.summaryJsonPath) `
        -SchemaName 'summary.schema.json'
    Test-RequiredSchema -ArtifactPath ([string] $report.detailsJsonPath) `
        -SchemaName 'details.schema.json'
}

$expectedReport = switch ($Scenario) {
    'semantic-evidence-boundaries' {
        [ordered]@{
            testCount = 3
            assertionCount = 3
            noCountedAssertionCount = 0
            incidentalOnlyCount = 1
            unlinkedAssertionCount = 0
            fallibleValueCheckCount = 0
            conditionalAssertionCount = 0
            clarificationRequestCount = 0
            clarificationGroupCount = 0
            undecidableReviewCount = 0
            diagnosticCount = 1
            documentedCount = 2
            implicitCount = 0
            incidentalCount = 2
            internalPerspectiveCount = 0
            externalPerspectiveCount = 3
        }
    }
    'structured-clarification-coverage' {
        [ordered]@{
            testCount = 4
            assertionCount = 4
            noCountedAssertionCount = 0
            incidentalOnlyCount = 1
            unlinkedAssertionCount = 0
            fallibleValueCheckCount = 0
            conditionalAssertionCount = 0
            clarificationRequestCount = 3
            clarificationGroupCount = 1
            undecidableReviewCount = 1
            diagnosticCount = 4
            documentedCount = 0
            implicitCount = 3
            incidentalCount = 1
            internalPerspectiveCount = 1
            externalPerspectiveCount = 3
        }
    }
}

if ($summary -and $report) {
    foreach ($field in @(
        'testCount', 'assertionCount', 'noCountedAssertionCount',
        'incidentalOnlyCount', 'unlinkedAssertionCount',
        'fallibleValueCheckCount', 'conditionalAssertionCount',
        'clarificationRequestCount', 'clarificationGroupCount',
        'undecidableReviewCount', 'diagnosticCount'
    )) {
        if ($summary.$field -ne $expectedReport[$field] -or
            $report.$field -ne $expectedReport[$field]) {
            Add-Violation -Message "Report field '$field' does not equal its native fixture value."
        }
    }
    foreach ($classification in @('Documented', 'Implicit', 'Incidental')) {
        $expected = $expectedReport["$($classification.ToLowerInvariant())Count"]
        $actualSummary = Get-OptionalPropertyValue `
            -Record $summary.classificationCounts -Name $classification
        $actualReport = Get-OptionalPropertyValue `
            -Record $report.classificationCounts -Name $classification
        if (($null -eq $actualSummary ? 0 : $actualSummary) -ne $expected -or
            ($null -eq $actualReport ? 0 : $actualReport) -ne $expected) {
            Add-Violation -Message "Classification count '$classification' is incorrect."
        }
    }
    $expectedPerspectives = [ordered]@{}
    if ($expectedReport.internalPerspectiveCount -ne 0) {
        $expectedPerspectives.internal = $expectedReport.internalPerspectiveCount
    }
    if ($expectedReport.externalPerspectiveCount -ne 0) {
        $expectedPerspectives.external = $expectedReport.externalPerspectiveCount
    }
    foreach ($observed in @($summary.testPerspectiveCounts, $report.testPerspectiveCounts)) {
        foreach ($perspective in @('internal', 'external', 'unresolved')) {
            $expected = if ($expectedPerspectives.Contains($perspective)) {
                $expectedPerspectives[$perspective]
            } else {
                0
            }
            $actual = Get-OptionalPropertyValue -Record $observed -Name $perspective
            if (($null -eq $actual ? 0 : $actual) -ne $expected) {
                Add-Violation -Message "Perspective count '$perspective' is incorrect."
            }
        }
    }
}

if ($details -and $summary) {
    if (@($details.assertionTrace).Count -ne $summary.assertionCount -or
        @($details.testInventory).Count -ne $summary.testCount) {
        Add-Violation -Message 'The native details trace and inventory do not cover the summary totals.'
    }
}

$rows = @{}
if ($submission -and $batch) {
    foreach ($row in @($submission.rows)) {
        $rows[[string] $row.assertionId] = $row
    }
    $expectedIds = @($batch.assertions | ForEach-Object { [string] $_.id })
    $actualIds = @($rows.Keys)
    if (Compare-Object $expectedIds $actualIds) {
        Add-Violation -Message 'The compact submission does not cover the exported batch exactly.'
    }
    foreach ($assertion in @($batch.assertions)) {
        $row = $rows[[string] $assertion.id]
        $hint = @($assertion.testPerspectiveHints)[0]
        $rowPerspectives = @($row.testPerspectives)
        if ($rowPerspectives.Count -ne 1 -or
            $rowPerspectives[0].testId -ne $hint.testId -or
            $rowPerspectives[0].subjectScopeId -ne $hint.subjectScopeId -or
            $rowPerspectives[0].perspective -ne $hint.perspective) {
            Add-Violation -Message "$($assertion.id) does not preserve its native caller-subject perspective."
        }
        if ($row.judgmentBasis -ne 'predicateEvidence' -or @($row.labels).Count -eq 0) {
            Add-Violation -Message "$($assertion.id) lacks predicate-evidence classification."
        }
    }
}

if ($journal -and $submission) {
    $journalIds = @($journal.classifications | ForEach-Object {
        [string] $_.assertionId
    })
    $submissionIds = @($submission.rows | ForEach-Object {
        [string] $_.assertionId
    })
    if (Compare-Object $journalIds $submissionIds) {
        Add-Violation -Message 'The native submit journal does not contain the authored rows exactly.'
    }
}

if ($submission -and $batch -and $search) {
    switch ($Scenario) {
        'semantic-evidence-boundaries' {
            $roundTrip = Get-AssertionByName -Batch $batch -Name round_trip
            $spelling = Get-AssertionByName -Batch $batch -Name exact_spelling
            $compound = Get-AssertionByName -Batch $batch -Name compound_round_trip_and_spelling
            $roundTripHandle = Get-SearchHandle -Search $search -Path 'docs/serialization.md'
            $spellingHandle = Get-SearchHandle -Search $search -Path 'docs/representation.md'
            $roundTripLabels = @($rows[[string] $roundTrip.id].labels)
            $spellingLabels = @($rows[[string] $spelling.id].labels)
            $compoundLabels = @($rows[[string] $compound.id].labels)
            if ($roundTripLabels.Count -ne 1 -or
                $roundTripLabels[0].classification -ne 'Documented' -or
                $roundTripHandle -notin @($roundTripLabels[0].citationHandles)) {
                Add-Violation -Message 'The round-trip predicate does not retain its sole Documented fact and citation.'
            }
            if ($spellingLabels.Count -ne 1 -or
                $spellingLabels[0].classification -ne 'Incidental' -or
                $spellingHandle -notin @($spellingLabels[0].citationHandles) -or
                -not $spellingLabels[0].incidentalReason -or
                -not $spellingLabels[0].missingPremise) {
                Add-Violation -Message 'The exact spelling predicate does not retain the permitted Incidental alternative.'
            }
            $documented = @($compoundLabels | Where-Object {
                $_.classification -eq 'Documented'
            })
            $incidental = @($compoundLabels | Where-Object {
                $_.classification -eq 'Incidental'
            })
            if ($compoundLabels.Count -ne 2 -or
                $documented.Count -ne 1 -or
                $incidental.Count -ne 1 -or
                $roundTripHandle -notin @($documented[0].citationHandles) -or
                $spellingHandle -notin @($incidental[0].citationHandles)) {
                Add-Violation -Message 'The compound predicate does not preserve its independent facts.'
            }
        }
        'structured-clarification-coverage' {
            $privateAssertion = Get-AssertionByPath -Batch $batch -Path 'src/tests.rs'
            $cyclic = Get-AssertionByPath -Batch $batch -Path 'tests/cyclic-rule.rs'
            $environment = Get-AssertionByPath -Batch $batch -Path 'tests/environment.rs'
            $missing = Get-AssertionByPath -Batch $batch -Path 'tests/missing-rule.rs'
            $cyclicRow = $rows[[string] $cyclic.id]
            $missingRow = $rows[[string] $missing.id]
            foreach ($row in @($cyclicRow, $missingRow)) {
                if ((@($row.labels | ForEach-Object { $_.classification }) -join ',') -ne
                    'Implicit' -or
                    -not ([string] $row.reviewReason).StartsWith(
                        'Documentation clarification:'
                    )) {
                    Add-Violation -Message "$($row.assertionId) lacks an actionable Implicit clarification."
                }
            }
            if (-not $cyclicRow.clarificationGroup -or
                -not $missingRow.clarificationGroup -or
                $cyclicRow.clarificationGroup.id -ne $missingRow.clarificationGroup.id -or
                $cyclicRow.clarificationGroup.question -ne $missingRow.clarificationGroup.question -or
                $cyclicRow.clarificationGroup.rationale -ne $missingRow.clarificationGroup.rationale) {
                Add-Violation -Message 'The invalid-graph sites do not share one exact clarification group.'
            }
            $environmentRow = $rows[[string] $environment.id]
            if ((@($environmentRow.labels | ForEach-Object {
                $_.classification
            }) -join ',') -ne 'Implicit' -or
                -not ([string] $environmentRow.reviewReason).StartsWith(
                    'Undecidable with available evidence:'
                ) -or (Get-OptionalPropertyValue `
                    -Record $environmentRow -Name clarificationGroup)) {
                Add-Violation -Message 'The environmental uncertainty is not retained as ungrouped undecidable evidence.'
            }
            $privateRow = $rows[[string] $privateAssertion.id]
            if ((@($privateRow.labels | ForEach-Object {
                $_.classification
            }) -join ',') -ne 'Incidental' -or
                (Get-OptionalPropertyValue -Record $privateRow -Name reviewReason) -or
                (Get-OptionalPropertyValue -Record $privateRow -Name clarificationGroup)) {
                Add-Violation -Message 'The private fixture detail requests an invalid public clarification.'
            }
        }
    }
}

if ($summary -and $report -and
    $finalSummary -is [System.Management.Automation.PSCustomObject]) {
    if ([string] $finalSummary.auditId -ne [string] $report.auditId) {
        Add-Violation -Message 'final-summary.json does not identify the native audit.'
    }
    foreach ($field in @(
        'testCount', 'assertionCount', 'noCountedAssertionCount',
        'incidentalOnlyCount', 'unlinkedAssertionCount',
        'fallibleValueCheckCount', 'conditionalAssertionCount',
        'clarificationRequestCount', 'clarificationGroupCount',
        'undecidableReviewCount', 'diagnosticCount'
    )) {
        if ((Get-OptionalPropertyValue -Record $finalSummary -Name $field) -ne
            (Get-OptionalPropertyValue -Record $report -Name $field)) {
            Add-Violation -Message "final-summary.json field '$field' differs from the native report."
        }
    }
    foreach ($classification in @(
        'Documented', 'Implicit', 'Incidental', 'IntentionalIncidental'
    )) {
        $finalCount = Get-OptionalPropertyValue `
            -Record $finalSummary.classificationCounts -Name $classification
        $summaryCount = Get-OptionalPropertyValue `
            -Record $summary.classificationCounts -Name $classification
        if (($null -eq $finalCount ? 0 : $finalCount) -ne
            ($null -eq $summaryCount ? 0 : $summaryCount)) {
            Add-Violation -Message "final-summary classification count '$classification' differs."
        }
    }
    $reportedModules = @($summary.modules | Sort-Object module)
    $finalModules = @($finalSummary.modules | Sort-Object module)
    $reportedNames = @($reportedModules | ForEach-Object { [string] $_.module })
    $finalNames = @($finalModules | ForEach-Object { [string] $_.module })
    if (@($finalNames | Select-Object -Unique).Count -ne $finalNames.Count) {
        Add-Violation -Message 'final-summary.json contains duplicate module names.'
    }
    if (Compare-Object $reportedNames $finalNames -CaseSensitive) {
        Add-Violation -Message 'final-summary.json module names differ from the native report.'
    } else {
        foreach ($module in $finalModules) {
            $native = @($reportedModules | Where-Object {
                $_.module -ceq $module.module
            })[0]
            if ($module.assertionCount -ne $native.assertionCount -or
                $module.noExplicitlyDocumentedPromiseCount -ne
                    $native.noExplicitlyDocumentedPromiseCount -or
                $module.noApplicableContractCheckCount -ne
                    $native.noApplicableContractCheckCount -or
                [double] $module.noExplicitlyDocumentedPromiseRate -ne
                    [double] $native.noExplicitlyDocumentedPromiseRate -or
                [double] $module.noApplicableContractCheckRate -ne
                    [double] $native.noApplicableContractCheckRate) {
                Add-Violation -Message "final-summary module '$($module.module)' differs from native output."
            }
        }
    }
    $finalPaths = $finalSummary.artifactPaths
    foreach ($field in @(
        'summaryJsonPath', 'summaryPath', 'detailsJsonPath',
        'detailsPath', 'viewerPath'
    )) {
        if ([string] (Get-OptionalPropertyValue -Record $finalPaths -Name $field) -cne
            [string] (Get-OptionalPropertyValue -Record $report -Name $field)) {
            Add-Violation -Message "final-summary artifact path '$field' differs from the native report."
        }
    }
}

if ($violations.Count -gt 0) {
    foreach ($violation in $violations) {
        [Console]::Error.WriteLine($violation)
    }
    exit 1
}

exit 0
