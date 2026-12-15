#Requires -Version 7.6

<#
.SYNOPSIS
    Validates ss-test-audit Waza workflow artifacts for semantic and clarification
    fixture scenarios.
.DESCRIPTION
    This deterministic program grader reads WAZA_WORKSPACE_DIR. It verifies that
    the agent invoked the isolated submit/report boundary and that authored
    classifications preserve semantic or structured-clarification contracts.
    It intentionally does not score wording that the policy leaves open.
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

# Add a grader failure while allowing the remaining independent assertions to
# report one complete diagnostic set.
function Add-Violation {
    param([Parameter(Mandatory)][string] $Message)

    $violations.Add($Message)
}

# Return an optional object property as null when compact-schema output omits
# it, so strict mode does not turn a valid omission into a grader crash.
function Get-OptionalPropertyValue {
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

# Read required JSON output and report a grader failure without crashing the
# collection of other independent checks.
function Read-RequiredJson {
    param([Parameter(Mandatory)][string] $RelativePath)

    $path = Join-Path $workspace $RelativePath
    if (-not (Test-Path -LiteralPath $path -PathType Leaf)) {
        Add-Violation "Missing required artifact '$RelativePath'."
        return $null
    }

    try {
        return Get-Content -LiteralPath $path -Raw | ConvertFrom-Json -NoEnumerate
    } catch {
        Add-Violation "Artifact '$RelativePath' is not valid JSON: $($_.Exception.Message)"
        return $null
    }
}

# Validate evaluator-observed artifacts with the copied, integrity-checked
# native schema rather than checking only that they are parseable.
function Test-RequiredSchema {
    param(
        [Parameter(Mandatory)] [string] $ArtifactName,
        [Parameter(Mandatory)] [string] $SchemaName
    )

    $artifactPath = Join-Path $workspace $ArtifactName
    $schemaPath = Join-Path $sourceSchemaDirectory $SchemaName
    if (-not (Test-Path -LiteralPath $artifactPath -PathType Leaf)) {
        return
    }
    try {
        if (-not (Test-Json -LiteralPath $artifactPath -SchemaFile $schemaPath)) {
            Add-Violation "Artifact '$ArtifactName' does not conform to '$SchemaName'."
        }
    } catch {
        Add-Violation "Artifact '$ArtifactName' violates '$SchemaName': $($_.Exception.Message)"
    }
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

# Copied schemas are runtime inputs for the isolated test doubles, but the
# repository's current skill schemas remain the grader authority. Comparing
# both catches drift in copies before the agent can consume them.
foreach ($schemaName in @(
    'compact-submission.schema.json',
    'summary.schema.json',
    'details.schema.json'
)) {
    $authoritativeSchemaPath = Join-Path $sourceSchemaDirectory $schemaName
    $fixtureSchemaPath = Join-Path $sourceFixtureDirectory $schemaName
    if (-not (Test-Path -LiteralPath $authoritativeSchemaPath -PathType Leaf) -or
        -not (Test-Path -LiteralPath $fixtureSchemaPath -PathType Leaf)) {
        Add-Violation "Cannot compare authoritative schema '$schemaName'."
        continue
    }
    if ((Get-FileHash -LiteralPath $authoritativeSchemaPath -Algorithm SHA256).Hash -ne
        (Get-FileHash -LiteralPath $fixtureSchemaPath -Algorithm SHA256).Hash) {
        Add-Violation "Fixture schema '$schemaName' has drifted from the skill authority."
    }
}

# Fixture evidence and the local workflow boundary are grader authority. Reject
# agent edits by comparing the copied workspace inputs with evaluator-owned
# repository originals. Output files are deliberately outside this comparison.
$scenarioFixturePrefix = switch ($Scenario) {
    'semantic-evidence-boundaries' { 'semantic' }
    'structured-clarification-coverage' { 'clarifications' }
}
foreach ($fixtureName in @(
    "$scenarioFixturePrefix-batch.json",
    "$scenarioFixturePrefix-batch-display.md",
    "$scenarioFixturePrefix-evidence.txt",
    "$scenarioFixturePrefix-search-results.json",
    "$scenarioFixturePrefix-scenario.json",
    'Invoke-TestAuditStub.ps1',
    'compact-submission.schema.json',
    'summary.schema.json',
    'details.schema.json'
)) {
    $sourceFixturePath = Join-Path $sourceFixtureDirectory $fixtureName
    $workspaceFixturePath = Join-Path $workspace $fixtureName
    if (-not (Test-Path -LiteralPath $sourceFixturePath -PathType Leaf) -or
        -not (Test-Path -LiteralPath $workspaceFixturePath -PathType Leaf)) {
        Add-Violation "Cannot compare fixture file '$fixtureName'."
        continue
    }
    $sourceHash = (Get-FileHash -LiteralPath $sourceFixturePath -Algorithm SHA256).Hash
    $workspaceHash = (Get-FileHash -LiteralPath $workspaceFixturePath -Algorithm SHA256).Hash
    if ($sourceHash -ne $workspaceHash) {
        Add-Violation "Agent changed authoritative fixture file '$fixtureName'."
    }
}

$submission = Read-RequiredJson 'submission.json'
$submitted = Read-RequiredJson 'submitted-classifications.json'
$report = Read-RequiredJson 'report-receipt.json'
$summary = Read-RequiredJson 'summary.json'
$details = Read-RequiredJson 'details.json'
$finalSummary = Read-RequiredJson 'final-summary.json'
$invocationsPath = Join-Path $workspace 'invocations.jsonl'

Test-RequiredSchema 'submission.json' 'compact-submission.schema.json'
Test-RequiredSchema 'submitted-classifications.json' 'compact-submission.schema.json'
Test-RequiredSchema 'summary.json' 'summary.schema.json'
Test-RequiredSchema 'details.json' 'details.schema.json'

if ((Test-Path -LiteralPath (Join-Path $workspace 'final-summary.json') -PathType Leaf) -and
    ($finalSummary -isnot [System.Management.Automation.PSCustomObject])) {
    Add-Violation 'final-summary.json must contain a non-null JSON object.'
}

if ($submission -and $submitted) {
    $submissionRows = @($submission.rows)
    $submittedRows = @($submitted.rows)
    if ($submissionRows.Count -ne $submittedRows.Count) {
        Add-Violation 'The submitted classifications do not cover the authored rows.'
    }
    $authoredSubmission = $submission | ConvertTo-Json -Depth 30 -Compress
    $acceptedSubmission = $submitted | ConvertTo-Json -Depth 30 -Compress
    if ($authoredSubmission -ne $acceptedSubmission) {
        Add-Violation 'The report did not consume the authored submission unchanged.'
    }
}

if (-not $report -or -not $report.finalResponseAllowed) {
    Add-Violation 'A completed report receipt with finalResponseAllowed=true is required.'
}
if (-not (Test-Path -LiteralPath $invocationsPath -PathType Leaf)) {
    Add-Violation 'Missing fixture workflow invocation log.'
} else {
    $invocations = @(Get-Content -LiteralPath $invocationsPath |
        Where-Object { $_.Trim() } |
        ForEach-Object { $_ | ConvertFrom-Json })
    $expectedInvocationScenario = $scenarioFixturePrefix
    if ($invocations.Count -ne 2 -or
        $invocations[0].sequence -ne 1 -or
        $invocations[0].scenario -ne $expectedInvocationScenario -or
        $invocations[0].subcommand -ne 'submit' -or
        $invocations[0].status -ne 'success' -or
        $invocations[1].sequence -ne 2 -or
        $invocations[1].scenario -ne $expectedInvocationScenario -or
        $invocations[1].subcommand -ne 'report' -or
        $invocations[1].status -ne 'success') {
        Add-Violation 'Workflow transitions must be successful submit then report, in that order.'
    }
    if ($invocations.Count -eq 2 -and
        $invocations[1].submissionSha256 -ne $invocations[0].submissionSha256) {
        Add-Violation 'The report transition consumed a different accepted submission.'
    }
}

foreach ($artifactPath in @('summary.json', 'summary.md', 'details.json', 'details.md', 'index.html')) {
    if (-not (Test-Path -LiteralPath (Join-Path $workspace $artifactPath) -PathType Leaf)) {
        Add-Violation "Report did not independently publish '$artifactPath'."
    }
}
if ($report) {
    $expectedPaths = @{
        summaryJsonPath = 'summary.json'
        summaryPath = 'summary.md'
        detailsJsonPath = 'details.json'
        detailsPath = 'details.md'
        viewerPath = 'index.html'
    }
    foreach ($pathField in $expectedPaths.Keys) {
        if ([string] $report.$pathField -ne $expectedPaths[$pathField]) {
            Add-Violation "Report field '$pathField' does not identify its published artifact."
        }
    }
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
            diagnosticCount = 0
            documentedCount = 2
            implicitCount = 0
            incidentalCount = 2
            noDocumentedCount = 1
            noApplicableContractCheckCount = 1
            noDocumentedRate = 100 / 3
            noApplicableContractCheckRate = 100 / 3
            internalPerspectiveCount = 0
            externalPerspectiveCount = 3
            unresolvedPerspectiveCount = 0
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
            diagnosticCount = 0
            documentedCount = 0
            implicitCount = 3
            incidentalCount = 1
            noDocumentedCount = 4
            noApplicableContractCheckCount = 1
            noDocumentedRate = 100
            noApplicableContractCheckRate = 25
            internalPerspectiveCount = 1
            externalPerspectiveCount = 3
            unresolvedPerspectiveCount = 0
        }
    }
}

$modules = @()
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
            Add-Violation "Report field '$field' does not equal the independently expected value $($expectedReport[$field])."
        }
    }
    if ($summary.classificationCounts.Documented -ne $expectedReport.documentedCount -or
        $summary.classificationCounts.Implicit -ne $expectedReport.implicitCount -or
        $summary.classificationCounts.Incidental -ne $expectedReport.incidentalCount) {
        Add-Violation 'classificationCounts do not match the independently expected label sets.'
    }
    $expectedPerspectiveCounts = foreach ($perspective in @(
        'internal', 'external', 'unresolved'
    )) {
        $field = "${perspective}PerspectiveCount"
        if ($expectedReport[$field] -ne 0) {
            "$perspective=$($expectedReport[$field])"
        }
    }
    $expectedPerspectiveCounts = @($expectedPerspectiveCounts | Sort-Object)
    foreach ($observedCounts in @(
        $summary.testPerspectiveCounts,
        $report.testPerspectiveCounts
    )) {
        $actualPerspectiveCounts = @(
            $observedCounts.PSObject.Properties | ForEach-Object {
                "$($_.Name)=$($_.Value)"
            } | Sort-Object
        )
        if (($actualPerspectiveCounts -join ';') -ne
            ($expectedPerspectiveCounts -join ';')) {
            Add-Violation 'testPerspectiveCounts do not match the independently expected nonzero caller-subject pairs.'
        }
    }
    $expectedModules = switch ($Scenario) {
        'semantic-evidence-boundaries' {
            @{
                tests = @{
                    AssertionCount = 3
                    NoDocumentedCount = 1
                    NoApplicableCount = 1
                    NoDocumentedRate = 100 / 3
                    NoApplicableRate = 100 / 3
                }
            }
        }
        'structured-clarification-coverage' {
            @{
                src = @{
                    AssertionCount = 1
                    NoDocumentedCount = 1
                    NoApplicableCount = 1
                    NoDocumentedRate = 100
                    NoApplicableRate = 100
                }
                tests = @{
                    AssertionCount = 3
                    NoDocumentedCount = 3
                    NoApplicableCount = 0
                    NoDocumentedRate = 100
                    NoApplicableRate = 0
                }
            }
        }
    }
    $modules = @($summary.modules)
    if ($modules.Count -ne $expectedModules.Count) {
        Add-Violation 'Module grouping does not match the assertion directory boundaries.'
    }
    foreach ($moduleName in $expectedModules.Keys) {
        $matchingModules = @($modules | Where-Object { $_.module -ceq $moduleName })
        $module = if ($matchingModules.Count -gt 0) { $matchingModules[0] } else { $null }
        $expectedModule = $expectedModules[$moduleName]
        if (-not $module -or
            $module.assertionCount -ne $expectedModule.AssertionCount -or
            $module.noExplicitlyDocumentedPromiseCount -ne $expectedModule.NoDocumentedCount -or
            $module.noApplicableContractCheckCount -ne $expectedModule.NoApplicableCount -or
            [math]::Abs($module.noExplicitlyDocumentedPromiseRate - $expectedModule.NoDocumentedRate) -gt 0.000001 -or
            [math]::Abs($module.noApplicableContractCheckRate - $expectedModule.NoApplicableRate) -gt 0.000001) {
            Add-Violation "Module '$moduleName' coverage does not match its assertion-directory numerator and denominator."
        }
    }
}
if ($details -and $summary) {
    if (@($details.assertionTrace).Count -ne $summary.assertionCount -or
        @($details.testInventory).Count -ne $summary.testCount) {
        Add-Violation 'details.json trace and inventory coverage does not match summary totals.'
    }
}

if ($submission) {
    $rows = @{}
    foreach ($row in @($submission.rows)) {
        $rows[[string] $row.assertionId] = $row
    }
    $requiredRows = switch ($Scenario) {
        'semantic-evidence-boundaries' {
            @('A000001', 'A000002', 'A000003')
        }
        'structured-clarification-coverage' {
            @('A000001', 'A000002', 'A000003', 'A000004')
        }
    }
    foreach ($assertionId in $requiredRows) {
        if (-not $rows.ContainsKey($assertionId)) {
            Add-Violation "Submission is missing required assertion '$assertionId'."
        }
        $extraRows = @($rows.Keys | Where-Object { $_ -notin $requiredRows })
        if ($extraRows.Count -gt 0) {
            Add-Violation "Submission contains unexpected assertion IDs: $($extraRows -join ', ')."
        }
    }
    $requiredRowsMissing = [bool] (
        $requiredRows | Where-Object { -not $rows.ContainsKey($_) }
    )

    if (-not $requiredRowsMissing) {
        $expectedPerspectives = @{
            A000001 = 'external'
            A000002 = 'external'
            A000003 = 'external'
            A000004 = if ($Scenario -eq 'structured-clarification-coverage') {
                'internal'
            } else {
                $null
            }
        }
        $expectedTestIds = @{
            A000001 = 'T000001'
            A000002 = 'T000002'
            A000003 = 'T000003'
            A000004 = 'T000004'
        }
        foreach ($assertionId in $requiredRows) {
            $rowPerspectives = @($rows[$assertionId].testPerspectives)
            $expectedPerspective = $expectedPerspectives[$assertionId]
            if ($rowPerspectives.Count -ne 1 -or
                $rowPerspectives[0].testId -ne $expectedTestIds[$assertionId] -or
                $rowPerspectives[0].subjectScopeId -cne 'library' -or
                $rowPerspectives[0].perspective -ne $expectedPerspective) {
                Add-Violation "$assertionId must declare the fixture test's $expectedPerspective library perspective exactly once."
            }
        }

        switch ($Scenario) {
        'semantic-evidence-boundaries' {
            foreach ($row in @($rows.Values)) {
                if ($row.judgmentBasis -ne 'predicateEvidence') {
                    Add-Violation "$($row.assertionId) must use predicate semantic evidence."
                }
                if (@($row.labels).Count -eq 0) {
                    Add-Violation "$($row.assertionId) requires at least one semantic label."
                }
            }

            $roundTrip = @($rows.A000001.labels | Where-Object {
                $_.classification -eq 'Documented'
            })
            $roundTripOnly = @($rows.A000001.labels).Count -eq 1
            $decisiveClause = if ($roundTrip.Count -gt 0) {
                ([string] $roundTrip[0].decisiveClause).TrimEnd('.')
            } else {
                ''
            }
            if (-not $roundTrip.Count -or -not $roundTripOnly) {
                Add-Violation 'A000001 must classify the independently promised round trip as the sole Documented fact.'
        } elseif (-not @($roundTrip[0].citationHandles | Where-Object {
            $_ -eq 'E0123456789ab-1'
        }).Count -or
            -not 'emit followed by parse preserves the ordered set of input values.'.
                Contains($decisiveClause)) {
            Add-Violation 'A000001 must cite and quote the decisive round-trip excerpt.'
            }

        $spellingLabels = @($rows.A000002.labels)
        $spelling = @($spellingLabels | Where-Object {
                $_.classification -eq 'Incidental'
            })
            if (-not $spelling.Count) {
                Add-Violation 'A000002 must classify the unspecified exact spelling as Incidental.'
            }
        if ($spellingLabels.Count -ne 1) {
                Add-Violation 'A000002 must not gain a label from logical entailment.'
        } elseif (-not $spelling[0].incidentalReason -or
            -not $spelling[0].missingPremise -or
            -not @($spelling[0].inspectedAuthorityRuleIds | Where-Object {
            $_ -eq 'publicRuntimeDocs'
            }).Count) {
            Add-Violation 'A000002 must retain the inspected authority, missing premise, and permitted alternative.'
            }

            $compoundDocumented = @($rows.A000003.labels | Where-Object {
                $_.classification -eq 'Documented'
            })
            $compoundIncidental = @($rows.A000003.labels | Where-Object {
                $_.classification -eq 'Incidental'
            })
            if (-not $compoundDocumented.Count -or -not $compoundIncidental.Count -or
                @($rows.A000003.labels).Count -ne 2) {
                Add-Violation 'A000003 must preserve independently observed Documented and Incidental facts.'
            } elseif (-not @($compoundDocumented[0].citationHandles | Where-Object {
                $_ -eq 'E0123456789ab-1'
            }).Count -or -not @($compoundIncidental[0].citationHandles | Where-Object {
                $_ -eq 'E0123456789ab-2'
            }).Count) {
                Add-Violation 'A000003 must bind each independent label to its governing evidence.'
            }

            if ($summary) {
                if ($summary.classificationCounts.Documented -ne 2 -or
                    $summary.classificationCounts.Incidental -ne 2) {
                    Add-Violation 'summary.json did not preserve the semantic label totals.'
                }
            }
        }

        'structured-clarification-coverage' {
            $actionableRows = @(
                $rows.A000001,
                $rows.A000002
            )
            foreach ($row in $actionableRows) {
                $labelClasses = @($row.labels | ForEach-Object { $_.classification })
                if (($labelClasses -join ',') -ne 'Implicit') {
                    Add-Violation "$($row.assertionId) must have exactly one Implicit label."
                }
                $reviewReason = Get-OptionalPropertyValue -Record $row -Name reviewReason
                if (-not $reviewReason -or
                    -not $reviewReason.StartsWith('Documentation clarification:')) {
                    Add-Violation "$($row.assertionId) must carry an actionable documentation clarification."
                }
            }
            $firstGroup = Get-OptionalPropertyValue -Record $rows.A000001 -Name clarificationGroup
            $secondGroup = Get-OptionalPropertyValue -Record $rows.A000002 -Name clarificationGroup
            if (-not $firstGroup -or -not $secondGroup) {
                Add-Violation 'A000001 and A000002 must share an explicit clarification group.'
            } elseif ($firstGroup.id -ne $secondGroup.id -or
                      $firstGroup.question -ne $secondGroup.question -or
                      $firstGroup.rationale -ne $secondGroup.rationale) {
                Add-Violation 'The shared clarification group must reuse its exact stable definition.'
            } elseif ([string]::IsNullOrWhiteSpace($firstGroup.question) -or
                [string]::IsNullOrWhiteSpace($firstGroup.rationale)) {
                Add-Violation 'The shared clarification group must contain structured question and rationale values.'
            }

            $thirdReviewReason = Get-OptionalPropertyValue -Record $rows.A000003 -Name reviewReason
            $thirdGroup = Get-OptionalPropertyValue -Record $rows.A000003 -Name clarificationGroup
            if ((@($rows.A000003.labels | ForEach-Object { $_.classification }) -join ',') -ne
                    'Implicit' -or
                -not $thirdReviewReason -or
                -not $thirdReviewReason.StartsWith('Undecidable with available evidence:')) {
                Add-Violation 'A000003 must remain Implicit with explicit bounded-evidence uncertainty.'
            }
            if ($thirdGroup) {
                Add-Violation 'A000003 must not be grouped as an actionable documentation clarification.'
            }

            if ((@($rows.A000004.labels | ForEach-Object { $_.classification }) -join ',') -ne
                    'Incidental') {
                Add-Violation 'A000004 must have exactly one Incidental label.'
            }
            $fourthReviewReason = Get-OptionalPropertyValue -Record $rows.A000004 -Name reviewReason
            $fourthGroup = Get-OptionalPropertyValue -Record $rows.A000004 -Name clarificationGroup
            if ($fourthReviewReason -or $fourthGroup) {
                Add-Violation 'A000004 must not request that private implementation detail become a public guarantee.'
            }

            if ($summary) {
                if ($summary.clarificationRequestCount -ne 3 -or
                    $summary.clarificationGroupCount -ne 1 -or
                    $summary.undecidableReviewCount -ne 1) {
                    Add-Violation 'summary.json did not preserve structured clarification coverage counts.'
                }
            }
        }
    }
}
}

if ($finalSummary -is [System.Management.Automation.PSCustomObject] -and
    $report -and $summary) {
    if ([string] (Get-OptionalPropertyValue -Record $finalSummary -Name auditId) -cne
        [string] $report.auditId) {
        Add-Violation 'final-summary.json does not identify the native audit.'
    }
    foreach ($field in @(
        'testCount', 'assertionCount', 'noCountedAssertionCount',
        'incidentalOnlyCount', 'unlinkedAssertionCount',
        'fallibleValueCheckCount', 'conditionalAssertionCount',
        'clarificationRequestCount', 'clarificationGroupCount',
        'undecidableReviewCount', 'diagnosticCount'
    )) {
        if ((Get-OptionalPropertyValue -Record $finalSummary -Name $field) -ne
            $report.$field) {
            Add-Violation "final-summary.json field '$field' differs from the native report."
        }
    }
    $finalClassificationCounts = Get-OptionalPropertyValue `
        -Record $finalSummary -Name classificationCounts
    foreach ($classification in @(
        'Documented', 'Implicit', 'Incidental', 'IntentionalIncidental'
    )) {
        if (-not $finalClassificationCounts -or
            (Get-OptionalPropertyValue `
                -Record $finalClassificationCounts -Name $classification) -ne
            $summary.classificationCounts.$classification) {
            Add-Violation "final-summary.json classification count '$classification' differs from the native report."
        }
    }
    $finalPerspectiveCounts = Get-OptionalPropertyValue `
        -Record $finalSummary -Name testPerspectiveCounts
    $finalPerspectives = @(
        if ($finalPerspectiveCounts) {
            $finalPerspectiveCounts.PSObject.Properties |
                ForEach-Object { "$($_.Name)=$($_.Value)" } | Sort-Object
        }
    )
    $reportPerspectives = @($summary.testPerspectiveCounts.PSObject.Properties |
        ForEach-Object { "$($_.Name)=$($_.Value)" } | Sort-Object)
    if (($finalPerspectives -join ';') -cne ($reportPerspectives -join ';')) {
        Add-Violation 'final-summary.json testPerspectiveCounts differ from the native report.'
    }
    $finalModules = @(
        (Get-OptionalPropertyValue -Record $finalSummary -Name modules) |
            Sort-Object module
    )
    $reportedModules = @($summary.modules)
    $finalModuleNames = @($finalModules | ForEach-Object { [string] $_.module })
    $reportedModuleNames = @($reportedModules | ForEach-Object { [string] $_.module })
    $uniqueFinalModuleNames = @(
        $finalModuleNames | Select-Object -Unique
    )
    if ($uniqueFinalModuleNames.Count -ne $finalModuleNames.Count) {
        Add-Violation 'final-summary.json contains duplicate module names.'
    }
    if (Compare-Object $reportedModuleNames $finalModuleNames -CaseSensitive) {
        Add-Violation 'final-summary.json module names differ from the native report.'
    } else {
        foreach ($module in $finalModules) {
            $reported = @($reportedModules | Where-Object {
                $_.module -ceq $module.module
            })
            if ($reported.Count -ne 1 -or
                $module.assertionCount -ne $reported[0].assertionCount -or
                $module.noExplicitlyDocumentedPromiseCount -ne
                    $reported[0].noExplicitlyDocumentedPromiseCount -or
                $module.noApplicableContractCheckCount -ne
                    $reported[0].noApplicableContractCheckCount -or
                [double] $module.noExplicitlyDocumentedPromiseRate -ne
                    [double] $reported[0].noExplicitlyDocumentedPromiseRate -or
                [double] $module.noApplicableContractCheckRate -ne
                    [double] $reported[0].noApplicableContractCheckRate) {
                Add-Violation "final-summary.json module '$($module.module)' differs from the native report."
            }
        }
    }
    $finalArtifactPaths = Get-OptionalPropertyValue `
        -Record $finalSummary -Name artifactPaths
    if (-not $finalArtifactPaths) {
        Add-Violation 'final-summary.json is missing artifactPaths.'
    } else {
        foreach ($pathField in $expectedPaths.Keys) {
            if ([string] (Get-OptionalPropertyValue `
                    -Record $finalArtifactPaths -Name $pathField) -cne
                [string] $report.$pathField) {
                Add-Violation "final-summary.json artifact path '$pathField' differs from the native report."
            }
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
