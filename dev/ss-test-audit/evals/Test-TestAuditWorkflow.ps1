#Requires -Version 7.6

<#
.SYNOPSIS
    Validates native ss-test-audit workflow artifacts.
.DESCRIPTION
    Reads WAZA_WORKSPACE_DIR and verifies that the agent submitted a compact
    batch through the native binary, then consumed the resulting report
    artifacts. The grader verifies semantic classification boundaries and
    native report integrity without requiring a synthetic summary.
#>

[CmdletBinding(PositionalBinding = $false)]
param(
    [Parameter(Mandatory)]
    [ValidateSet('semantic-evidence-boundaries')]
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

# Returns an array property as one pipeline object so scalar JSON values cannot
# become arrays through PowerShell's normal pipeline enumeration.
function Get-ExactPropertyValue {
    [CmdletBinding(PositionalBinding = $false)]
    param(
        [Parameter(Mandatory)] [psobject] $Record,
        [Parameter(Mandatory)] [string] $Name
    )

    $property = $Record.PSObject.Properties[$Name]
    if ($null -eq $property) {
        return $null
    }
    Write-Output -NoEnumerate -InputObject $property.Value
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
    return (Get-OptionalPropertyValue -Record $Record -Name $Name)
}

function Get-ToolEventJsonResults {
    [CmdletBinding(PositionalBinding = $false)]
    param([AllowNull()] [object] $Event)

    $result = Get-ToolEventProperty -Record $Event -Name 'result'
    foreach ($content in @(
        Get-ToolEventProperty -Record $result -Name 'content'
        Get-ToolEventProperty -Record $result -Name 'detailedContent'
    )) {
        if ($content -is [pscustomobject] -or
            $content -is [Collections.IDictionary]) {
            Write-Output -NoEnumerate $content
            continue
        }
        $texts = if ($content -is [Array]) {
            @($content | ForEach-Object { [string] $_ })
        } else {
            @([string] $content)
        }
        foreach ($text in $texts) {
            if ([string]::IsNullOrWhiteSpace($text)) {
                continue
            }
            try {
                $parsed = $text | ConvertFrom-Json -NoEnumerate
                Write-Output -InputObject $parsed
            } catch {
                foreach ($line in @($text -split '\r?\n')) {
                    if ($line -notmatch '^\s*\{') {
                        continue
                    }
                    try {
                        $parsedLine = $line | ConvertFrom-Json -NoEnumerate
                        Write-Output -InputObject $parsedLine
                    } catch {
                        continue
                    }
                }
            }
        }
    }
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

# Recomputes report rates from the immutable assertion inventory and accepted
# classifications so agent-authored report files cannot become their own authority.
function Get-ExpectedModuleSummaries {
    [CmdletBinding(PositionalBinding = $false)]
    param(
        [Parameter(Mandatory)]
        [object] $Batch,

        [Parameter(Mandatory)]
        [Collections.IDictionary] $PersistedRows
    )

    $modules = @{}
    foreach ($assertion in @($Batch.assertions)) {
        $classification = $PersistedRows[[string] $assertion.id]
        if ($null -eq $classification) {
            continue
        }
        $normalizedPath = ([string] $assertion.path) -replace '\\', '/'
        $separatorIndex = $normalizedPath.LastIndexOf('/')
        $moduleName = if ($separatorIndex -lt 0) {
            '<root>'
        } else {
            $normalizedPath.Substring(0, $separatorIndex)
        }
        if (-not $modules.ContainsKey($moduleName)) {
            $modules[$moduleName] = [ordered]@{
                module = $moduleName
                assertionCount = 0
                noExplicitlyDocumentedPromiseCount = 0
                noApplicableContractCheckCount = 0
            }
        }
        $module = $modules[$moduleName]
        $module.assertionCount++
        $labels = @($classification.labels)
        if (-not @($labels | Where-Object {
            $_.classification -eq 'Documented'
        })) {
            $module.noExplicitlyDocumentedPromiseCount++
        }
        if (@($labels | Where-Object {
            $_.classification -notin @('Incidental', 'IntentionalIncidental')
        }).Count -eq 0) {
            $module.noApplicableContractCheckCount++
        }
    }

    foreach ($module in @($modules.Values)) {
        $module.noExplicitlyDocumentedPromiseRate =
            [double] $module.noExplicitlyDocumentedPromiseCount *
            100.0 / [double] $module.assertionCount
        $module.noApplicableContractCheckRate =
            [double] $module.noApplicableContractCheckCount *
            100.0 / [double] $module.assertionCount
    }
    return @($modules.Values | Sort-Object module)
}

# Recognizes compact evidence handles and resolved native citations through the
# same scenario assertion.
function Test-LabelReferencesEvidence {
    [CmdletBinding(PositionalBinding = $false)]
    param(
        [Parameter(Mandatory)] [psobject] $Label,
        [Parameter(Mandatory)] [string] $Handle,
        [Parameter(Mandatory)] [string] $Path
    )

    $handles = Get-ExactPropertyValue -Record $Label -Name 'citationHandles'
    if ($null -ne $handles -and $handles -isnot [System.Array]) {
        return $false
    }
    if ($null -ne $handles -and $handles -ccontains $Handle) {
        return $true
    }
    $citations = Get-ExactPropertyValue -Record $Label -Name 'citations'
    if ($citations -isnot [System.Array]) {
        return $false
    }
    return $Path -in @($citations | ForEach-Object {
        Get-OptionalPropertyValue -Record $_ -Name 'path'
    })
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

# Normalizes object member order while retaining array order so authored JSON can
# be compared as data rather than as serialization.
function ConvertTo-CanonicalJsonValue {
    [CmdletBinding(PositionalBinding = $false)]
    param([Parameter(Mandatory)] [AllowNull()] [object] $Value)

    if ($null -eq $Value) {
        return $null
    }
    if ($Value -is [Collections.IDictionary]) {
        $canonical = [ordered]@{}
        foreach ($key in @($Value.Keys | Sort-Object)) {
            $canonical[[string] $key] = ConvertTo-CanonicalJsonValue -Value $Value[$key]
        }
        return $canonical
    }
    if ($Value -is [pscustomobject]) {
        $canonical = [ordered]@{}
        foreach ($property in @($Value.PSObject.Properties | Sort-Object Name)) {
            $canonical[$property.Name] = ConvertTo-CanonicalJsonValue -Value $property.Value
        }
        return $canonical
    }
    if ($Value -is [Collections.IEnumerable] -and $Value -isnot [string]) {
        return @($Value | ForEach-Object {
            ConvertTo-CanonicalJsonValue -Value $_
        })
    }
    return $Value
}

function Test-EquivalentJson {
    [CmdletBinding(PositionalBinding = $false)]
    param(
        [Parameter(Mandatory)] [AllowNull()] [object] $Expected,
        [Parameter(Mandatory)] [AllowNull()] [object] $Actual
    )

    $canonicalExpected = ConvertTo-CanonicalJsonValue -Value $Expected
    $canonicalActual = ConvertTo-CanonicalJsonValue -Value $Actual
    return (ConvertTo-Json -InputObject $canonicalExpected -Depth 50 -Compress) -ceq
        (ConvertTo-Json -InputObject $canonicalActual -Depth 50 -Compress)
}

# JSON numbers deserialize into several numeric CLR types. Counts use JSON
# integer semantics, so exclude booleans and fractional numeric values before
# PowerShell can coerce them during comparisons.
function Test-JsonIntegerValue {
    [CmdletBinding(PositionalBinding = $false)]
    param([Parameter(Mandatory)] [AllowNull()] [object] $Value)

    if ($null -eq $Value) {
        return $true
    }
    if ($Value -is [bool]) {
        return $false
    }

    return $Value -is [byte] -or
        $Value -is [sbyte] -or
        $Value -is [short] -or
        $Value -is [ushort] -or
        $Value -is [int] -or
        $Value -is [uint] -or
        $Value -is [long] -or
        $Value -is [ulong] -or
        $Value -is [System.Numerics.BigInteger]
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

$scenarioFixturePrefix = 'semantic'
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

if ([string]::IsNullOrWhiteSpace($env:WAZA_GRADING_CONTEXT) -or
    -not (Test-Path -LiteralPath $env:WAZA_GRADING_CONTEXT -PathType Leaf)) {
    Add-Violation -Message 'Waza grading context is required to verify native command results.'
}
$gradingContext = if (Test-Path -LiteralPath $env:WAZA_GRADING_CONTEXT -PathType Leaf) {
    Get-Content -LiteralPath $env:WAZA_GRADING_CONTEXT -Raw | ConvertFrom-Json
} else {
    $null
}
$submitReceipts = @()
$reportReceipts = @()
foreach ($event in @(
    if ($null -ne $gradingContext) { $gradingContext.tool_events } else { @() }
)) {
    if ((Get-ToolEventProperty -Record $event -Name 'success') -ne $true) {
        continue
    }
    $args = Get-ToolEventProperty -Record $event -Name 'args'
    $command = [string] (Get-ToolEventProperty -Record $args -Name 'command')
    $results = @(Get-ToolEventJsonResults -Event $event)
    if ($command -match 'test-audit\s+submit(?:\s|$)') {
        $submitReceipts += @($results | Where-Object {
            $null -ne $_ -and $_.PSObject.Properties.Match('record').Count -gt 0
        })
    }
    if ($command -match 'test-audit\s+report(?:\s|$)') {
        $reportReceipts += @($results | Where-Object {
            $null -ne $_ -and
                $_.PSObject.Properties.Match('summaryJsonPath').Count -gt 0
        })
    }
}
$submitReceipt = $null
if ($submitReceipts.Count -gt 0) {
    $submitReceipt = @($submitReceipts)[-1]
}
$report = $null
if ($reportReceipts.Count -gt 0) {
    $report = @($reportReceipts)[-1]
}
$batch = Read-JsonPath -Path (
    Join-Path $workspace "$scenarioFixturePrefix/$scenarioFixturePrefix-batch.json"
)
$search = Read-JsonPath -Path (
    Join-Path $workspace "$scenarioFixturePrefix/$scenarioFixturePrefix-search-results.json"
)
$journal = Read-JsonPath -Path (Join-Path $stateDirectory 'classifications.json')

$journalClassificationsValid = $false
if ($journal -isnot [System.Management.Automation.PSCustomObject]) {
    Add-Violation -Message 'classifications.json must contain a non-null JSON object.'
} else {
    $classifications = Get-ExactPropertyValue -Record $journal -Name 'classifications'
    if ($classifications -isnot [System.Array]) {
        Add-Violation -Message 'classifications.json classifications must be an array.'
    } else {
        $journalClassificationsValid = $true
        for ($index = 0; $index -lt $classifications.Count; $index++) {
            if ($classifications[$index] -isnot
                [System.Management.Automation.PSCustomObject]) {
                Add-Violation -Message "classifications.json classification $index must be a non-null JSON object."
                $journalClassificationsValid = $false
            }
        }
    }
}

if (-not $submitReceipt) {
    Add-Violation -Message 'A successful native test-audit submit result is required.'
} else {
    if ($submitReceipt.nextAction -ne 'report' -or
        $submitReceipt.record.nextAction -ne 'report' -or
        $submitReceipt.record.remaining -ne 0) {
        Add-Violation -Message 'The native submit receipt did not complete the bounded batch.'
    }
    if ($submitReceipt.finalResponseAllowed) {
        Add-Violation -Message 'The native submit transition must defer final response to report.'
    }
    $classificationPath = ConvertTo-ComparablePath -Path (
        [string] $submitReceipt.record.classificationPath
    )
    $expectedClassificationPath = ConvertTo-ComparablePath -Path (
        Join-Path $stateDirectory 'classifications.json'
    )
    if ($classificationPath -cne $expectedClassificationPath -or
        $submitReceipt.record.completed -ne 3) {
        Add-Violation -Message 'The native submit result is not bound to the completed fixture journal.'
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

$expectedReport = [ordered]@{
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
    diagnosticCount = 2
    documentedCount = 2
    implicitCount = 0
    incidentalCount = 2
    internalPerspectiveCount = 0
    externalPerspectiveCount = 3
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
            if (-not (Test-JsonIntegerValue -Value $actual)) {
                Add-Violation -Message "Perspective count '$perspective' must be an integer."
                continue
            }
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

$persistedRows = @{}
if ($journalClassificationsValid) {
    foreach ($classification in $classifications) {
        $persistedRows[[string] $classification.assertionId] = $classification
    }
    $expectedIds = @($batch.assertions | ForEach-Object { [string] $_.id })
    $actualIds = @($persistedRows.Keys)
    if (Compare-Object $expectedIds $actualIds) {
        Add-Violation -Message 'The native submit journal does not cover the exported batch exactly.'
    }
    foreach ($assertion in @($batch.assertions)) {
        $row = $persistedRows[[string] $assertion.id]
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

if ($journalClassificationsValid -and $details) {
    if ($report -and (
        $report.judgmentJournalSha256 -cne $details.judgmentJournalSha256 -or
        $summary.judgmentJournalSha256 -cne $details.judgmentJournalSha256
    )) {
        Add-Violation -Message 'The native report artifacts disagree about the persisted judgment journal digest.'
    }

    $reportedRows = @{}
    $trace = @($details.assertionTrace)
    foreach ($entry in $trace) {
        $reportedRows[[string] $entry.classification.assertionId] = $entry.classification
    }
    $journalIds = @($classifications | ForEach-Object {
        [string] $_.assertionId
    })
    $traceIds = @($reportedRows.Keys)
    if (Compare-Object $journalIds $traceIds) {
        Add-Violation -Message 'The native report trace does not contain the persisted judgments exactly.'
    }
    foreach ($classification in $classifications) {
        $traceClassification = $reportedRows[[string] $classification.assertionId]
        if (-not (Test-EquivalentJson `
            -Expected $classification `
            -Actual $traceClassification)) {
            Add-Violation -Message "$($classification.assertionId) differs between the native journal and report trace."
        }
    }
}

if ($report -and $summary) {
    $generationDirectory = Split-Path -Parent ([string] $report.summaryJsonPath)
    $publicationDirectory = Split-Path -Parent $generationDirectory
    $generationName = Split-Path -Leaf $generationDirectory
    $expectedReportsDirectory = Join-Path $stateDirectory 'reports'
    if ((ConvertTo-ComparablePath -Path $publicationDirectory) -cne
        (ConvertTo-ComparablePath -Path $expectedReportsDirectory) -or
        $generationName -notmatch '^generation-\d+$') {
        Add-Violation -Message 'The native report is not a committed generation below the prepared state reports directory.'
    }
    $latest = Read-JsonPath -Path (Join-Path $publicationDirectory 'latest.json')
    $manifestPath = Join-Path $generationDirectory 'manifest.json'
    $manifest = Read-JsonPath -Path $manifestPath
    $latestIsObject = $latest -is
        [System.Management.Automation.PSCustomObject]
    $manifestIsObject = $manifest -is
        [System.Management.Automation.PSCustomObject]
    if (-not $latestIsObject) {
        Add-Violation -Message 'latest.json must contain a non-null JSON object.'
    }
    if (-not $manifestIsObject) {
        Add-Violation -Message 'manifest.json must contain a non-null JSON object.'
    }
    if ($latestIsObject -and $manifestIsObject) {
        $manifestSha256 = (Get-FileHash -LiteralPath $manifestPath -Algorithm SHA256).Hash
        if ($latest.schemaVersion -ne 1 -or
            $latest.directory -cne $generationName -or
            $latest.manifestSha256 -ine $manifestSha256 -or
            $latest.generation -ne $manifest.generation) {
            Add-Violation -Message 'The committed report pointer does not identify the exact generation manifest.'
        }
        if ($manifest.schemaVersion -ne 1 -or
            $manifest.complete -ne $true) {
            Add-Violation -Message 'The native report generation manifest is incomplete.'
        }
        foreach ($artifact in @(
            @{ Name = 'index.html'; ReceiptField = 'viewerPath' }
            @{ Name = 'details.json'; ReceiptField = 'detailsJsonPath' }
            @{ Name = 'details.md'; ReceiptField = 'detailsPath' }
            @{ Name = 'summary.md'; ReceiptField = 'summaryPath' }
            @{ Name = 'summary.json'; ReceiptField = 'summaryJsonPath' }
        )) {
            $artifactName = $artifact.Name
            $artifactPath = Join-Path $generationDirectory $artifactName
            if (-not (Test-Path -LiteralPath $artifactPath -PathType Leaf)) {
                Add-Violation -Message "The native report manifest is missing '$artifactName'."
                continue
            }
            $receiptPath = [string] (
                Get-OptionalPropertyValue -Record $report -Name $artifact.ReceiptField
            )
            if ((ConvertTo-ComparablePath -Path $receiptPath) -cne
                (ConvertTo-ComparablePath -Path $artifactPath)) {
                Add-Violation -Message "The native report receipt does not bind '$artifactName' to the committed generation."
                continue
            }
            $expectedHash = Get-OptionalPropertyValue `
                -Record $manifest.artifacts -Name $artifactName
            $actualHash = (Get-FileHash -LiteralPath $artifactPath -Algorithm SHA256).Hash
            if ([string] $expectedHash -ine $actualHash) {
                Add-Violation -Message "The native report manifest hash for '$artifactName' is invalid."
            }
        }
    }
}

if ($journalClassificationsValid -and $search -and $batch -and $persistedRows.Count -gt 0) {
    $allSearchMatches = @($search.results | ForEach-Object {
        $_.matches
    })
    foreach ($classification in $classifications) {
        foreach ($label in @($classification.labels)) {
            $expectedEvidenceStatus = if ($label.classification -eq 'Implicit') {
                'Ambiguous'
            } else {
                'Confirmed'
            }
            if ($label.evidenceStatus -ne $expectedEvidenceStatus) {
                Add-Violation -Message "$($classification.assertionId) label evidence status differs from its persisted semantic category."
            }
            foreach ($citation in @($label.citations)) {
                $resolved = @($allSearchMatches | Where-Object {
                    $_.path -ceq $citation.path -and
                    $_.line -eq $citation.line -and
                    $_.endLine -eq $citation.endLine -and
                    $_.owner -ceq $citation.owner -and
                    $_.sourceRole -ceq $citation.sourceRole -and
                    $_.excerpt -ceq $citation.excerpt
                })
                if ($resolved.Count -ne 1) {
                    Add-Violation -Message "$($classification.assertionId) contains citation evidence that does not resolve to the native search result."
                }
            }
        }
    }

    $roundTrip = Get-AssertionByName -Batch $batch -Name round_trip
    $spelling = Get-AssertionByName -Batch $batch -Name exact_spelling
    $compound = Get-AssertionByName -Batch $batch -Name compound_round_trip_and_spelling
    $roundTripHandle = Get-SearchHandle -Search $search -Path 'docs/serialization.md'
    $spellingHandle = Get-SearchHandle -Search $search -Path 'docs/representation.md'
    $roundTripLabels = @($persistedRows[[string] $roundTrip.id].labels)
    $spellingLabels = @($persistedRows[[string] $spelling.id].labels)
    $compoundLabels = @($persistedRows[[string] $compound.id].labels)
    $roundTripCited = Test-LabelReferencesEvidence `
        -Label $roundTripLabels[0] `
        -Handle $roundTripHandle `
        -Path 'docs/serialization.md'
    if ($roundTripLabels.Count -ne 1 -or
        $roundTripLabels[0].classification -ne 'Documented' -or
        -not $roundTripCited) {
        Add-Violation -Message 'The round-trip predicate does not retain its sole Documented fact and citation.'
    }
    $spellingCited = Test-LabelReferencesEvidence `
        -Label $spellingLabels[0] `
        -Handle $spellingHandle `
        -Path 'docs/representation.md'
    if ($spellingLabels.Count -ne 1 -or
        $spellingLabels[0].classification -ne 'Incidental' -or
        -not $spellingCited -or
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
    $compoundRoundTripCited = Test-LabelReferencesEvidence `
        -Label $documented[0] `
        -Handle $roundTripHandle `
        -Path 'docs/serialization.md'
    $compoundSpellingCited = Test-LabelReferencesEvidence `
        -Label $incidental[0] `
        -Handle $spellingHandle `
        -Path 'docs/representation.md'
    if ($compoundLabels.Count -ne 2 -or
        $documented.Count -ne 1 -or
        $incidental.Count -ne 1 -or
        -not $compoundRoundTripCited -or
        -not $compoundSpellingCited) {
        Add-Violation -Message 'The compound predicate does not preserve its independent facts.'
    }
}

if ($summary -and $report) {
    $reportedModules = @($summary.modules | Sort-Object module)
    $expectedModules = @(Get-ExpectedModuleSummaries `
        -Batch $batch -PersistedRows $persistedRows)
    $reportedNames = @($reportedModules | ForEach-Object { [string] $_.module })
    $expectedNames = @($expectedModules | ForEach-Object { [string] $_.module })
    if (Compare-Object $expectedNames $reportedNames -CaseSensitive) {
        Add-Violation -Message 'Report module names differ from persisted native classifications.'
    } else {
        foreach ($module in $reportedModules) {
            $expected = @($expectedModules | Where-Object {
                $_.module -ceq $module.module
            })[0]
            if ($module.assertionCount -ne $expected.assertionCount -or
                $module.noExplicitlyDocumentedPromiseCount -ne
                    $expected.noExplicitlyDocumentedPromiseCount -or
                $module.noApplicableContractCheckCount -ne
                    $expected.noApplicableContractCheckCount -or
                [double] $module.noExplicitlyDocumentedPromiseRate -ne
                    [double] $expected.noExplicitlyDocumentedPromiseRate -or
                [double] $module.noApplicableContractCheckRate -ne
                    [double] $expected.noApplicableContractCheckRate) {
                Add-Violation -Message "Report module '$($module.module)' differs from persisted native classifications."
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
