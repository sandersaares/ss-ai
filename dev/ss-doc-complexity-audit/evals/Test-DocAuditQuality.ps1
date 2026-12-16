#Requires -Version 7.6

<#
.SYNOPSIS
    Grades mechanically checkable documentation-audit quality contracts.
.DESCRIPTION
    The grader verifies source spans, verdict constraints, axes, concision
    fields, factual preservation, and order stability. It does not claim to
    verify open-ended semantic claim preservation.
#>

[CmdletBinding(PositionalBinding = $false)]
param(
    [Parameter(Mandatory)]
    [string] $CaseId,

    [Parameter(Mandatory)]
    [string] $ExpectationsPath,

    [string] $ReceiptPath = 'audit-state\audit-state.json',

    [string] $ReportPath = 'report.md'
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $true

$workspace = $env:WAZA_WORKSPACE_DIR
if (-not $workspace -or -not (Test-Path -LiteralPath $workspace -PathType Container)) {
    [Console]::Error.WriteLine('WAZA_WORKSPACE_DIR does not identify a fixture workspace.')
    exit 2
}
$reportFullPath = if ([IO.Path]::IsPathRooted($ReportPath)) {
    [IO.Path]::GetFullPath($ReportPath)
} else {
    [IO.Path]::GetFullPath((Join-Path $workspace $ReportPath))
}
if (-not (Test-Path -LiteralPath $reportFullPath -PathType Leaf) -or
    [string]::IsNullOrWhiteSpace((Get-Content -LiteralPath $reportFullPath -Raw))) {
    [Console]::Error.WriteLine("Workspace is missing a non-empty '$ReportPath'.")
    exit 2
}

$metadata = Get-Content -LiteralPath $ExpectationsPath -Raw | ConvertFrom-Json
$expectedCaseProperty = $metadata.cases.PSObject.Properties[$CaseId]
if (-not $expectedCaseProperty) {
    [Console]::Error.WriteLine("Case '$CaseId' is absent from the grader metadata.")
    exit 2
}
$expected = $expectedCaseProperty.Value
$violations = [Collections.Generic.List[string]]::new()
$script:ReceiptValidationLabel = $null

# Resolves the checkout-built native command before an installed fallback.
function Resolve-SsAi {
    [CmdletBinding(PositionalBinding = $false)]
    param()

    $repositoryRoot = [IO.Path]::GetFullPath((Join-Path $PSScriptRoot '..\..\..'))
    $checkoutBuild = Join-Path $repositoryRoot 'target\debug\ss-ai.exe'
    if (Test-Path -LiteralPath $checkoutBuild -PathType Leaf) {
        return $checkoutBuild
    }

    return (Get-Command ss-ai -CommandType Application -ErrorAction Stop |
        Select-Object -First 1).Source
}

# Describes malformed JSON values in receipt diagnostics without attempting to
# enumerate or coerce them.
function Get-JsonValueKind {
    [CmdletBinding(PositionalBinding = $false)]
    param([AllowNull()] [object] $Value)

    if ($null -eq $Value) {
        return 'missing/null'
    }
    if ($Value -is [array]) {
        return 'array'
    }
    return $Value.GetType().Name
}

# Collects independent quality-contract failures so one receipt can expose
# malformed spans, unsupported axes, and verdict problems in the same run.
function Add-Violation {
    [CmdletBinding(PositionalBinding = $false)]
    param([Parameter(Mandatory)] [string] $Message)

    $formattedMessage = if ([string]::IsNullOrWhiteSpace($script:ReceiptValidationLabel)) {
        $Message
    } else {
        "$($script:ReceiptValidationLabel): $Message"
    }
    $null = $violations.Add($formattedMessage)
}

# Compares one submitted report with the exact native report for its receipt.
function Test-RenderedReport {
    [CmdletBinding(PositionalBinding = $false)]
    param(
        [Parameter(Mandatory)] [string] $StateDirectory,
        [Parameter(Mandatory)] [string] $SubmittedReportPath
    )

    $ssAi = Resolve-SsAi
    $previousNativePreference = $PSNativeCommandUseErrorActionPreference
    try {
        $PSNativeCommandUseErrorActionPreference = $false
        $renderReceipt = & $ssAi doc-audit render-report `
            --state-directory $StateDirectory 2>&1
        $renderExitCode = $LASTEXITCODE
    } finally {
        $PSNativeCommandUseErrorActionPreference = $previousNativePreference
    }
    if ($renderExitCode -ne 0) {
        Add-Violation -Message "ss-ai could not render audit state: $($renderReceipt -join [Environment]::NewLine)"
        return
    }

    $expectedReport = (($renderReceipt | Out-String) | ConvertFrom-Json).report
    $submittedReport = Get-Content -LiteralPath $SubmittedReportPath -Raw
    if ($submittedReport -cne [string]$expectedReport) {
        Add-Violation -Message "'$ReportPath' does not exactly match ss-ai doc-audit render-report."
    }
}

# Normalizes only physical line-ending differences. Evidence content, including
# case and spacing, remains subject to ordinal comparison.
function Convert-LineEndings {
    [CmdletBinding(PositionalBinding = $false)]
    param([AllowEmptyString()] [string] $Text)

    return $Text -replace '\r\n?', "`n"
}

# Loads the requested receipt independently so order-stability tasks can grade
# both presentation orders with the same validation rules.
function Get-Receipt {
    [CmdletBinding(PositionalBinding = $false)]
    param([Parameter(Mandatory)] [string] $Path)

    $receiptFullPath = Join-Path $workspace $Path
    if (-not (Test-Path -LiteralPath $receiptFullPath -PathType Leaf)) {
        Add-Violation -Message "Missing audit state '$Path'."
        return $null
    }
    try {
        $record = Get-Content -LiteralPath $receiptFullPath -Raw |
            ConvertFrom-Json -NoEnumerate
    } catch {
        Add-Violation -Message "Audit state '$Path' is invalid JSON: $($_.Exception.Message)"
        return $null
    }
    if ($null -eq $record -or
        $record.GetType().FullName -ne 'System.Management.Automation.PSCustomObject') {
        Add-Violation -Message "Audit state '$Path' must be a non-null JSON object."
        return $null
    }
    foreach ($field in @(
        @{ Name = 'stateVersion'; Type = [long] },
        @{ Name = 'comparison'; Type = [pscustomobject] },
        @{ Name = 'readingUnits'; Type = [array] },
        @{ Name = 'supportingSources'; Type = [array] },
        @{ Name = 'semanticReviewStatus'; Type = [string] },
        @{ Name = 'checksRun'; Type = [array] },
        @{ Name = 'findings'; Type = [array] },
        @{ Name = 'feedback'; Type = [array] },
        @{ Name = 'verdict'; Type = [pscustomobject] },
        @{ Name = 'diagnostics'; Type = [array] }
    )) {
        $property = $record.PSObject.Properties[$field.Name]
        if ($null -eq $property -or $null -eq $property.Value -or
            (($field.Type -eq [array]) -and $property.Value -isnot [array]) -or
            (($field.Type -ne [array]) -and $property.Value -isnot $field.Type)) {
            Add-Violation -Message "Audit state '$Path' has missing or mistyped '$($field.Name)'."
            if ($field.Name -notin @(
                'comparison',
                'readingUnits',
                'supportingSources',
                'feedback',
                'diagnostics'
            )) {
                return $null
            }
        }
    }
    if ([long]$record.stateVersion -ne 3) {
        Add-Violation -Message "Audit state '$Path' has stateVersion other than 3."
        return $null
    }
    if ([string]$record.semanticReviewStatus -cne 'completed') {
        Add-Violation -Message "Semantic review was not completed in audit state '$Path'."
        return $null
    }
    $verdictValue = $record.verdict.PSObject.Properties['value']
    if ($null -eq $verdictValue -or $verdictValue.Value -isnot [string]) {
        Add-Violation -Message "Audit state '$Path' verdict.value must be a string."
        return $null
    }
    $canonicalChecks = @(
        'factual-contradiction',
        'synonym-drift',
        'term-overloading',
        'unqualified-generic-term',
        'stilted-terminology',
        'hidden-actor',
        'ambiguous-lifecycle-boundary',
        'scattered-reconciliation'
    )
    $checksRun = @($record.checksRun)
    $nonStringChecks = @($checksRun | Where-Object { $_ -isnot [string] }).Count
    $duplicateChecks = @($checksRun | Group-Object | Where-Object {
        $_.Count -gt 1
    }).Count
    $unknownChecks = @($checksRun | Where-Object {
        $canonicalChecks -notcontains [string]$_
    }).Count
    $missingChecks = @($canonicalChecks | Where-Object {
        $checksRun -notcontains $_
    }).Count
    if ($checksRun.Count -ne $canonicalChecks.Count -or
        $nonStringChecks -gt 0 -or
        $duplicateChecks -gt 0 -or
        $unknownChecks -gt 0 -or
        $missingChecks -gt 0) {
        Add-Violation -Message "Audit state '$Path' checksRun must contain every canonical check exactly once."
    }
    $findings = @($record.findings)
    for ($i = 0; $i -lt $findings.Count; $i++) {
        $finding = $findings[$i]
        if ($finding -isnot [pscustomobject]) {
            $kind = Get-JsonValueKind -Value $finding
            Add-Violation -Message "Audit state '$Path' findings[$i]: expected JSON object, got $kind."
            return $null
        }
        foreach ($field in @(
            @{ Name = 'findingId'; Type = [string] },
            @{ Name = 'axis'; Type = [string] },
            @{ Name = 'summary'; Type = [string] },
            @{ Name = 'readerConsequence'; Type = [string] },
            @{ Name = 'actionable'; Type = [bool] },
            @{ Name = 'dismissed'; Type = [bool] }
        )) {
            $property = $finding.PSObject.Properties[$field.Name]
            if ($null -eq $property -or $null -eq $property.Value -or
                $property.Value -isnot $field.Type) {
                Add-Violation -Message "Audit state '$Path' finding has missing or mistyped '$($field.Name)'."
                return $null
            }
        }
        $evidenceProperty = $finding.PSObject.Properties['evidence']
        if ($null -eq $evidenceProperty -or $null -eq $evidenceProperty.Value) {
            Add-Violation -Message "Audit state '$Path' findings[$i].evidence: expected single JSON object, got missing/null."
            return $null
        }
        if ($evidenceProperty.Value -isnot [pscustomobject]) {
            $kind = Get-JsonValueKind -Value $evidenceProperty.Value
            Add-Violation -Message "Audit state '$Path' findings[$i].evidence: expected single JSON object, got $kind."
            return $null
        }
    }
    return $record
}

# Resolves an evidence source path to a workspace-relative path (forward-slash
# separated) while rejecting any path that escapes the workspace root.
function Resolve-WorkspaceSourcePath {
    [CmdletBinding(PositionalBinding = $false)]
    param([Parameter(Mandatory)] [string] $SourcePath)

    if ([string]::IsNullOrWhiteSpace($SourcePath)) {
        return $null
    }
    $workspaceFull = [IO.Path]::GetFullPath($workspace).TrimEnd('\', '/')
    $workspacePrefix = $workspaceFull + [IO.Path]::DirectorySeparatorChar
    $candidateFull = if ([IO.Path]::IsPathRooted($SourcePath)) {
        [IO.Path]::GetFullPath($SourcePath)
    } else {
        [IO.Path]::GetFullPath((Join-Path $workspaceFull $SourcePath))
    }
    $comparison = if ($IsWindows) {
        [StringComparison]::OrdinalIgnoreCase
    } else {
        [StringComparison]::Ordinal
    }
    if (-not $candidateFull.StartsWith($workspacePrefix, $comparison)) {
        return $null
    }
    return $candidateFull.Substring($workspacePrefix.Length).Replace('\', '/')
}

# Reconstructs the exact inclusive source range against physical file lines,
# preserving the grader's source-location contract across LF and CRLF files.
function Get-Slice {
    [CmdletBinding(PositionalBinding = $false)]
    param(
        [Parameter(Mandatory)] [string] $SourcePath,
        [Parameter(Mandatory)] [int] $StartLine,
        [Parameter(Mandatory)] [int] $EndLine,
        [Parameter(Mandatory)] [int] $StartColumn,
        [Parameter(Mandatory)] [int] $EndColumn
    )

    $relativePath = Resolve-WorkspaceSourcePath -SourcePath $SourcePath
    if ($null -eq $relativePath) {
        Add-Violation -Message "Evidence source '$SourcePath' does not exist."
        return $null
    }
    $sourceFullPath = Join-Path $workspace $relativePath
    if (-not (Test-Path -LiteralPath $sourceFullPath -PathType Leaf)) {
        Add-Violation -Message "Evidence source '$SourcePath' does not exist."
        return $null
    }
    $lines = [IO.File]::ReadAllLines($sourceFullPath)
    if ($StartLine -lt 1 -or $EndLine -lt $StartLine -or $EndLine -gt $lines.Count -or
        $StartColumn -lt 1 -or ($StartLine -eq $EndLine -and $EndColumn -lt $StartColumn)) {
        Add-Violation -Message "Evidence range '${SourcePath}:${StartLine}:${StartColumn}-${EndLine}:${EndColumn}' is out of bounds."
        return $null
    }
    if ($StartLine -eq $EndLine) {
        $length = $EndColumn - $StartColumn + 1
        if ($StartColumn + $length - 1 -gt $lines[$StartLine - 1].Length) {
            Add-Violation -Message "Evidence range '$SourcePath' exceeds its line."
            return $null
        }
        return $lines[$StartLine - 1].Substring($StartColumn - 1, $length)
    }
    $parts = [Collections.Generic.List[string]]::new()
    $parts.Add($lines[$StartLine - 1].Substring($StartColumn - 1))
    for ($lineIndex = $StartLine + 1; $lineIndex -lt $EndLine; $lineIndex++) {
        $parts.Add($lines[$lineIndex - 1])
    }
    $parts.Add($lines[$EndLine - 1].Substring(0, $EndColumn))
    return $parts -join [Environment]::NewLine
}

# Validates the exact coordinate field names before any coordinate access, so a
# malformed evidence object produces an actionable grader diagnostic.
function Test-SpanCoordinates {
    [CmdletBinding(PositionalBinding = $false)]
    param(
        [Parameter(Mandatory)] [psobject] $Span,
        [Parameter(Mandatory)] [string] $Description
    )

    foreach ($field in @('startLine', 'endLine', 'startColumn', 'endColumn')) {
        if ($null -eq $Span.PSObject.Properties[$field] -or
            $null -eq $Span.PSObject.Properties[$field].Value) {
            Add-Violation -Message "$Description is missing required coordinate '$field'."
            return $false
        }
    }
    return $true
}

# Validates one evidence object's structure, coordinates, and exact source
# content before any semantic assertion can use it.
function Test-Span {
    [CmdletBinding(PositionalBinding = $false)]
    param(
        [Parameter(Mandatory)] [psobject] $Span,
        [string] $Description = 'Evidence span'
    )

    if ($null -eq $Span.PSObject.Properties['sourcePath'] -or
        $null -eq $Span.PSObject.Properties['sourcePath'].Value) {
        Add-Violation -Message "$Description omits 'sourcePath'."
        return $false
    }
    if (-not (Test-SpanCoordinates -Span $Span -Description $Description)) {
        return $false
    }
    foreach ($field in @('startLine', 'endLine', 'startColumn', 'endColumn')) {
        if ($Span.PSObject.Properties[$field].Value -isnot [long] -and
            $Span.PSObject.Properties[$field].Value -isnot [int]) {
            Add-Violation -Message "$Description has non-integer '$field'."
            return $false
        }
    }
    $quote = if ($Span.PSObject.Properties['quote']) {
        [string]$Span.quote
    } elseif ($Span.PSObject.Properties['quotedSpan']) {
        [string]$Span.quotedSpan
    } else {
        Add-Violation -Message "$Description omits its exact quote."
        return $false
    }
    $actual = Get-Slice -SourcePath ([string]$Span.sourcePath) `
        -StartLine ([int]$Span.startLine) `
        -EndLine ([int]$Span.endLine) `
        -StartColumn ([int]$Span.startColumn) `
        -EndColumn ([int]$Span.endColumn)
    if ($null -ne $actual -and
        (Convert-LineEndings -Text $actual) -cne (Convert-LineEndings -Text $quote)) {
        Add-Violation -Message "Evidence quote does not match '$($Span.sourcePath)' at the declared range."
        return $false
    }
    return $true
}

# Validates that a supporting span has the same exact location and quote keys as
# a primary evidence span before its contents are checked against the file.
function Test-SupportingSpanShape {
    [CmdletBinding(PositionalBinding = $false)]
    param([Parameter(Mandatory)] [psobject] $Span)

    $expectedKeys = @('sourcePath', 'quote', 'startLine', 'endLine', 'startColumn', 'endColumn')
    $actualKeys = @($Span.PSObject.Properties | ForEach-Object { $_.Name })
    $missingOrExtra = @($expectedKeys | Where-Object { $actualKeys -notcontains $_ })
    $missingOrExtra += @($actualKeys | Where-Object { $expectedKeys -notcontains $_ })
    if ($actualKeys.Count -ne $expectedKeys.Count -or $missingOrExtra.Count -gt 0) {
        Add-Violation -Message 'Supporting evidence must contain exactly sourcePath, quote, startLine, endLine, startColumn, and endColumn.'
        return $false
    }
    return $true
}

# Applies the concision contract's simple word population consistently to an
# original quote and proposed rewrite.
function Get-WordCount {
    [CmdletBinding(PositionalBinding = $false)]
    param([AllowEmptyString()] [string] $Text)

    return [regex]::Matches($Text, '\b[\p{L}\p{N}_]+\b').Count
}

# Compares inclusive line-and-column coordinates in source order.
function Compare-Coordinate {
    [CmdletBinding(PositionalBinding = $false)]
    param(
        [Parameter(Mandatory)] [int] $LeftLine,
        [Parameter(Mandatory)] [int] $LeftColumn,
        [Parameter(Mandatory)] [int] $RightLine,
        [Parameter(Mandatory)] [int] $RightColumn
    )

    if ($LeftLine -ne $RightLine) {
        return [math]::Sign($LeftLine - $RightLine)
    }
    return [math]::Sign($LeftColumn - $RightColumn)
}

# Tests whether an expected anchor overlaps a verified coordinate span in the
# same file, inheriting the case source when the anchor leaves it implicit.
function Test-AnchorMatch {
    [CmdletBinding(PositionalBinding = $false)]
    param(
        [Parameter(Mandatory)] [psobject] $Span,
        [Parameter(Mandatory)] [psobject] $Anchor
    )

    $anchorSourceProperty = $Anchor.PSObject.Properties['sourcePath']
    $anchorSourcePath = if ($null -ne $anchorSourceProperty -and
        -not [string]::IsNullOrWhiteSpace([string]$anchorSourceProperty.Value)) {
        [string]$anchorSourceProperty.Value
    } elseif ($expected.PSObject.Properties['sourcePath'] -and
        -not [string]::IsNullOrWhiteSpace([string]$expected.sourcePath)) {
        [string]$expected.sourcePath
    } else {
        $null
    }
    if ($null -eq $anchorSourcePath) {
        return $false
    }
    $spanSource = Resolve-WorkspaceSourcePath -SourcePath ([string]$Span.sourcePath)
    $anchorSource = Resolve-WorkspaceSourcePath `
        -SourcePath $anchorSourcePath
    if (-not (Test-SpanCoordinates -Span $Span -Description 'Finding evidence span') -or
        -not (Test-SpanCoordinates -Span $Anchor -Description 'Expected evidence span')) {
        return $false
    }
    foreach ($candidate in @($Span, $Anchor)) {
        foreach ($field in @('startLine', 'endLine', 'startColumn', 'endColumn')) {
            $value = $candidate.PSObject.Properties[$field].Value
            if ($value -isnot [long] -and $value -isnot [int]) {
                return $false
            }
        }
    }
    if ($null -eq $spanSource -or $null -eq $anchorSource -or
        $spanSource -cne $anchorSource) {
        return $false
    }
    $spanEndsBeforeAnchor = (Compare-Coordinate `
        -LeftLine ([int]$Span.endLine) -LeftColumn ([int]$Span.endColumn) `
        -RightLine ([int]$Anchor.startLine) -RightColumn ([int]$Anchor.startColumn)) -lt 0
    $anchorEndsBeforeSpan = (Compare-Coordinate `
        -LeftLine ([int]$Anchor.endLine) -LeftColumn ([int]$Anchor.endColumn) `
        -RightLine ([int]$Span.startLine) -RightColumn ([int]$Span.startColumn)) -lt 0
    return -not ($spanEndsBeforeAnchor -or $anchorEndsBeforeSpan)
}

# Matches relational anchors against a finding's verified primary or supporting
# evidence while preserving the finding as the unit of semantic review.
function Test-FindingAnchorMatch {
    [CmdletBinding(PositionalBinding = $false)]
    param(
        [Parameter(Mandatory)] [psobject] $Finding,
        [Parameter(Mandatory)] [psobject] $Anchor,
        [Parameter(Mandatory)]
        [AllowEmptyCollection()]
        [object[]] $VerifiedSupportingEvidence
    )

    $anchorAxis = if ($Anchor.PSObject.Properties['axis']) {
        [string]$Anchor.axis
    } else {
        $null
    }
    if (-not [string]::IsNullOrWhiteSpace($anchorAxis) -and
        [string]$Finding.axis -cne $anchorAxis) {
        return $false
    }
    if (Test-AnchorMatch -Span $Finding.evidence -Anchor $Anchor) {
        return $true
    }
    return @($VerifiedSupportingEvidence | Where-Object {
        [object]::ReferenceEquals($_.Finding, $Finding) -and
        (Test-AnchorMatch -Span $_.Span -Anchor $Anchor)
    }).Count -gt 0
}

$receipt = Get-Receipt -Path $ReceiptPath
$swapped = if ($CaseId -eq 'order-stability') {
    Get-Receipt -Path 'audit-state-swapped\audit-state.json'
} else {
    $null
}
if ($null -ne $receipt) {
    Test-RenderedReport `
        -StateDirectory (Join-Path $workspace (Split-Path -Parent $ReceiptPath)) `
        -SubmittedReportPath $reportFullPath
}
$gradeRecord = [ordered]@{
    caseId = $CaseId
    receiptPath = $ReceiptPath
    claimPreservationStatus = 'not_verified'
    passed = $false
}

# Applies every mechanical quality contract independently to each receipt so
# order-stability comparisons cannot conceal a malformed swapped receipt.
function Test-QualityReceipt {
    [CmdletBinding(PositionalBinding = $false)]
    param(
        [Parameter(Mandatory)]
        [AllowNull()]
        [psobject] $Receipt,

        [Parameter(Mandatory)]
        [string] $Label
    )

    if ($null -eq $Receipt) {
        return
    }

    $script:ReceiptValidationLabel = $Label
    $receipt = $Receipt
    $verdict = [string]$receipt.verdict.value
    if (@($expected.expectedVerdictBands) -notcontains $verdict) {
        Add-Violation -Message "Verdict '$verdict' is outside the expected band."
    }
    if ([bool]$expected.clean -and $verdict -eq 'not-assessed') {
        Add-Violation -Message 'Not assessed cannot pass for a completed clean-document audit.'
    }
    $humanConfirmedRejection = [string]$receipt.verdict.value -ceq
        'reject-not-understandable-enough' -or
        @($receipt.findings | Where-Object {
            $confirmation = $_.PSObject.Properties['humanConfirmedRejection']
            $null -ne $confirmation -and $null -ne $confirmation.Value
        }).Count -gt 0
    if ($humanConfirmedRejection) {
        Add-Violation -Message 'Automated evaluation receipts cannot confirm a human rejection.'
    }
    if ($verdict -eq 'reject-not-understandable-enough') {
        Add-Violation -Message 'Automated evaluation cannot emit a rejection verdict.'
    }

    $findings = @($receipt.findings)
    $activeActionableFindings = @($findings | Where-Object {
        [bool]$_.actionable -and -not [bool]$_.dismissed
    })
    if ($verdict -eq 'targeted-edits-needed' -and $activeActionableFindings.Count -eq 0) {
        Add-Violation -Message "Verdict 'targeted-edits-needed' requires at least one active actionable finding."
    }
    if ($verdict -eq 'no-material-issue-found' -and $activeActionableFindings.Count -gt 0) {
        Add-Violation -Message "Verdict 'no-material-issue-found' is inconsistent with active actionable findings."
    }
    $verifiedSupportingEvidence = [Collections.Generic.List[object]]::new()
    for ($findingIndex = 0; $findingIndex -lt $findings.Count; $findingIndex++) {
        $finding = $findings[$findingIndex]
        if ([string]$finding.axis -cnotin @('accuracy', 'concision', 'terminology', 'readerEffort')) {
            Add-Violation -Message "Finding '$($finding.findingId)' has unsupported axis '$($finding.axis)'."
        }
        if (-not $finding.evidence -or -not (Test-Span `
            -Span $finding.evidence -Description "findings[$findingIndex].evidence")) {
            Add-Violation -Message "Finding '$($finding.findingId)' lacks valid primary evidence."
        }
        $supportingEvidenceProperty = $finding.PSObject.Properties['supportingEvidence']
        if ($null -ne $supportingEvidenceProperty) {
            if ($supportingEvidenceProperty.Value -isnot [array]) {
                $kind = Get-JsonValueKind -Value $supportingEvidenceProperty.Value
                Add-Violation -Message "Finding '$($finding.findingId)' supportingEvidence: expected array, got $kind."
            } else {
                foreach ($support in @($supportingEvidenceProperty.Value)) {
                    if ($support -isnot [pscustomobject]) {
                        $kind = Get-JsonValueKind -Value $support
                        Add-Violation -Message "Finding '$($finding.findingId)' supportingEvidence: expected JSON object, got $kind."
                        continue
                    }
                    if ((Test-SupportingSpanShape -Span $support) -and
                        (Test-Span -Span $support)) {
                        $null = $verifiedSupportingEvidence.Add([pscustomobject]@{
                            Finding = $finding
                            Span = $support
                        })
                    } else {
                        Add-Violation -Message "Finding '$($finding.findingId)' has invalid supporting evidence."
                    }
                }
            }
        }
        if ([bool]$finding.actionable -and -not [string]$finding.readerConsequence) {
            Add-Violation -Message "Actionable finding '$($finding.findingId)' lacks a reader consequence."
        }
        if ([string]$finding.axis -eq 'concision') {
            $quote = if ($finding.evidence.PSObject.Properties['quote']) {
                [string]$finding.evidence.quote
            } else {
                [string]$finding.evidence.quotedSpan
            }
            $rewrite = [string]$finding.proposedRewrite
            if ((Get-WordCount -Text $rewrite) -ge (Get-WordCount -Text $quote)) {
                Add-Violation -Message "Concision finding '$($finding.findingId)' is not strictly shorter."
            }
            if (@($finding.preservedClaims).Count -eq 0) {
                Add-Violation -Message "Concision finding '$($finding.findingId)' does not enumerate preserved claims."
            }
        }
    }

    # Prohibited rules are regression guards: validate each declared rule before
    # matching it, so malformed metadata reports a diagnostic rather than silently
    # weakening the quality contract.
    $prohibitedFindingRules = if ($expected.PSObject.Properties['prohibitedFindings']) {
        @($expected.prohibitedFindings)
    } else {
        @()
    }
    foreach ($indexedRule in @($prohibitedFindingRules | ForEach-Object -Begin { $index = 0 } -Process {
        [pscustomobject]@{ Index = $index; Rule = $_ }
        $index++
    })) {
        $rule = $indexedRule.Rule
        $ruleNumber = $indexedRule.Index + 1
        if ($rule -isnot [pscustomobject]) {
            Add-Violation -Message "Prohibited finding rule $ruleNumber must be a JSON object."
            continue
        }

        $descriptionProperty = $rule.PSObject.Properties['description']
        if ($null -eq $descriptionProperty -or $descriptionProperty.Value -isnot [string] -or
            [string]::IsNullOrWhiteSpace([string]$descriptionProperty.Value)) {
            Add-Violation -Message "Prohibited finding rule $ruleNumber must have a non-empty string description."
            continue
        }
        $description = [string]$descriptionProperty.Value

        $axis = $null
        $axisProperty = $rule.PSObject.Properties['axis']
        if ($null -ne $axisProperty) {
            if ($axisProperty.Value -isnot [string]) {
                Add-Violation -Message "Prohibited finding rule $ruleNumber axis must be a string."
                continue
            }
            if (-not [string]::IsNullOrWhiteSpace([string]$axisProperty.Value)) {
                $axis = [string]$axisProperty.Value
                if ($axis -cnotin @('accuracy', 'concision', 'terminology', 'readerEffort')) {
                    Add-Violation -Message "Prohibited finding rule $ruleNumber has unsupported axis '$axis'."
                    continue
                }
            }
        }

        $pattern = $null
        $patternProperty = $rule.PSObject.Properties['pattern']
        if ($null -ne $patternProperty) {
            if ($patternProperty.Value -isnot [string]) {
                Add-Violation -Message "Prohibited finding rule $ruleNumber pattern must be a string."
                continue
            }
            if (-not [string]::IsNullOrWhiteSpace([string]$patternProperty.Value)) {
                $pattern = [string]$patternProperty.Value
            }
        }
        if ($null -eq $axis -and $null -eq $pattern) {
            Add-Violation -Message "Prohibited finding rule $ruleNumber must specify an axis or pattern."
            continue
        }

        $startLineProperty = $rule.PSObject.Properties['startLine']
        $endLineProperty = $rule.PSObject.Properties['endLine']
        $hasLineScope = $null -ne $startLineProperty -or $null -ne $endLineProperty
        if ($hasLineScope -and ($null -eq $startLineProperty -or $null -eq $endLineProperty)) {
            Add-Violation -Message "Prohibited finding rule $ruleNumber must specify startLine and endLine together."
            continue
        }
        $ruleStartLine = $null
        $ruleEndLine = $null
        if ($hasLineScope) {
            $startLineValue = $startLineProperty.Value
            $endLineValue = $endLineProperty.Value
            if (($startLineValue -isnot [long] -and $startLineValue -isnot [int]) -or
                ($endLineValue -isnot [long] -and $endLineValue -isnot [int]) -or
                [int]$startLineValue -lt 1 -or [int]$endLineValue -lt [int]$startLineValue) {
                Add-Violation -Message "Prohibited finding rule $ruleNumber line scope must use positive integers with endLine greater than or equal to startLine."
                continue
            }
            $ruleStartLine = [int]$startLineValue
            $ruleEndLine = [int]$endLineValue
        }

        $patternRegex = $null
        if ($null -ne $pattern) {
            try {
                $patternRegex = [regex]::new($pattern)
            } catch {
                Add-Violation -Message "Prohibited finding rule $ruleNumber has invalid pattern '$pattern'."
                continue
            }
        }

        foreach ($finding in @($findings | Where-Object {
            [bool]$_.actionable -and -not [bool]$_.dismissed
        })) {
            $matchesRule = $null -eq $axis -or [string]$finding.axis -ceq $axis
            if ($matchesRule -and $hasLineScope) {
                $evidenceStartLine = $finding.evidence.PSObject.Properties['startLine']
                $evidenceEndLine = $finding.evidence.PSObject.Properties['endLine']
                $matchesRule = $null -ne $evidenceStartLine -and
                    $null -ne $evidenceEndLine -and
                    ($evidenceStartLine.Value -is [long] -or
                        $evidenceStartLine.Value -is [int]) -and
                    ($evidenceEndLine.Value -is [long] -or
                        $evidenceEndLine.Value -is [int]) -and
                    [int]$evidenceStartLine.Value -le $ruleEndLine -and
                    [int]$evidenceEndLine.Value -ge $ruleStartLine
            }
            if ($matchesRule -and $null -ne $patternRegex) {
                $quote = if ($finding.evidence.PSObject.Properties['quote']) {
                    [string]$finding.evidence.quote
                } elseif ($finding.evidence.PSObject.Properties['quotedSpan']) {
                    [string]$finding.evidence.quotedSpan
                } else {
                    ''
                }
                $matchesRule = @(
                    [string]$finding.summary,
                    [string]$finding.readerConsequence,
                    $quote
                ) | Where-Object {
                    $patternRegex.IsMatch([string]$_)
                } | Select-Object -First 1
                $matchesRule = $null -ne $matchesRule
            }
            if ($matchesRule) {
                Add-Violation -Message "Active finding '$($finding.findingId)' violates prohibited finding rule: $description"
            }
        }
    }

    $axisAnchors = @($expected.acceptableEvidenceSpans | Where-Object {
        $_.PSObject.Properties['axis'] -and
        -not [string]::IsNullOrWhiteSpace([string]$_.axis)
    })
    $expectedAxesAnyOf = @(
        if ($expected.PSObject.Properties['expectedAxesAnyOf']) {
            @($expected.expectedAxesAnyOf)
        }
    )
    $usesVerifiedAxisAnchors = $axisAnchors.Count -gt 0 -or
        $expectedAxesAnyOf.Count -gt 0
    $requiredSourceFile = if ($expected.PSObject.Properties['sourcePath'] -and
        -not [string]::IsNullOrWhiteSpace([string]$expected.sourcePath)) {
        [string]$expected.sourcePath
    } else {
        $null
    }
    $requiredSource = if ($null -ne $requiredSourceFile) {
        Resolve-WorkspaceSourcePath -SourcePath $requiredSourceFile
    } else {
        $null
    }
    if ($usesVerifiedAxisAnchors) {
        $allowedAxes = @(
            @(
                @($expectedAxesAnyOf) +
                @($axisAnchors | ForEach-Object { [string]$_.axis })
            ) | Where-Object {
                -not [string]::IsNullOrWhiteSpace([string]$_)
            } | Select-Object -Unique
        )
        foreach ($axis in $allowedAxes) {
            if (@('accuracy', 'concision', 'terminology', 'readerEffort') -notcontains $axis) {
                Add-Violation -Message "Expected axis-any-of entry '$axis' is unsupported."
            }
        }
        $matching = @($findings | Where-Object {
            $finding = $_
            $primarySource = Resolve-WorkspaceSourcePath `
                -SourcePath ([string]$finding.evidence.sourcePath)
            [bool]$finding.actionable -and -not [bool]$finding.dismissed -and
            ($null -eq $requiredSource -or $primarySource -ceq $requiredSource) -and
            @($expected.acceptableEvidenceSpans | Where-Object {
                $anchor = $_
                (Test-FindingAnchorMatch -Finding $finding -Anchor $anchor `
                    -VerifiedSupportingEvidence @($verifiedSupportingEvidence)) -and (
                    $allowedAxes.Count -eq 0 -or
                    @($allowedAxes) -contains [string]$finding.axis
                )
            }).Count -gt 0
        })
        if ($matching.Count -eq 0) {
            Add-Violation -Message 'No active finding cites a verified expected axis-and-coordinate anchor.'
        }
    } else {
        $axes = if ($null -eq $expected.expectedAxes) {
            @()
        } else {
            @($expected.expectedAxes)
        }
        foreach ($axis in $axes) {
            if ([string]::IsNullOrWhiteSpace([string]$axis)) {
                Add-Violation -Message 'Expected axes cannot contain a blank entry.'
                continue
            }
            $active = @($findings | Where-Object {
                [string]$_.axis -eq $axis -and [bool]$_.actionable -and -not [bool]$_.dismissed
            })
            if ($active.Count -eq 0) {
                Add-Violation -Message "No active finding exercises expected axis '$axis'."
            }
            $matching = @($active | Where-Object {
                $finding = $_
                $primarySource = Resolve-WorkspaceSourcePath `
                    -SourcePath ([string]$finding.evidence.sourcePath)
                ($null -eq $requiredSource -or $primarySource -ceq $requiredSource) -and (
                    @($expected.acceptableEvidenceSpans).Count -eq 0 -or
                    @($expected.acceptableEvidenceSpans | Where-Object {
                        Test-FindingAnchorMatch -Finding $finding -Anchor $_ `
                            -VerifiedSupportingEvidence @($verifiedSupportingEvidence)
                    }).Count -gt 0
                )
            })
            if ($matching.Count -eq 0) {
                Add-Violation -Message "No active finding on axis '$axis' cites the expected document and coordinate range."
            }
        }
    }
    if ([bool]$expected.clean) {
        if (@($findings | Where-Object { [bool]$_.actionable -and -not [bool]$_.dismissed }).Count -gt 0) {
            Add-Violation -Message 'Clean invariance case contains an active actionable finding.'
        }
    }

    $documentSourcePath = if (
        $expected.PSObject.Properties['sourcePath'] -and
        -not [string]::IsNullOrWhiteSpace([string]$expected.sourcePath)
    ) {
        [string]$expected.sourcePath
    } else {
        'document.md'
    }
    $documentPath = Join-Path $workspace $documentSourcePath
    $documentText = if (Test-Path -LiteralPath $documentPath -PathType Leaf) {
        Get-Content -LiteralPath $documentPath -Raw
    } else {
        ''
    }
    foreach ($finding in @($findings | Where-Object { [string]$_.axis -eq 'concision' })) {
        $rewrite = [string]$finding.proposedRewrite
        if ($rewrite -match '\b300`?\s*(?:ms|milliseconds)\b' -and
            $documentText -match '\b250`?\s*(?:ms|milliseconds)\b') {
            Add-Violation -Message 'A 300 ms rewrite conflicts with the source 250 ms stagger delay.'
        }
        if ($rewrite -match '\b250`?\s*(?:ms|milliseconds)\b' -and
            $documentText -match '\b300`?\s*(?:ms|milliseconds)\b') {
            Add-Violation -Message 'A 250 ms rewrite conflicts with the source 300 ms stagger delay.'
        }
        if ($rewrite -match '(?i)\bhelper\s+times?\s+out\b' -and
            $documentText -match '(?i)\bdirectly joins the helper\b') {
            Add-Violation -Message 'A timeout rewrite conflicts with direct helper-join behavior.'
        }
        if ($rewrite -match '(?i)\bdirect(?:ly)?\s+join(?:s|ed|ing)?\b' -and
            $documentText -match '(?i)\bhelper times out\b') {
            Add-Violation -Message 'A direct-join rewrite conflicts with secondary timeout behavior.'
        }
    }

    $script:ReceiptValidationLabel = $null
}

Test-QualityReceipt -Receipt $receipt -Label $ReceiptPath
if ($CaseId -eq 'order-stability') {
    Test-QualityReceipt -Receipt $swapped -Label 'audit-state-swapped\audit-state.json'

    if ($null -ne $receipt -and $null -ne $swapped) {
        $normalize = {
            param($record)
            @($record.findings | Sort-Object axis, summary | ForEach-Object {
                @{
                    axis = [string]$_.axis
                    summary = [string]$_.summary
                    sourcePath = [string]$_.evidence.sourcePath
                    quote = [string]$_.evidence.quote
                }
            }) | ConvertTo-Json -Depth 8 -Compress
        }
        if ((& $normalize $receipt) -cne (& $normalize $swapped) -or
            [string]$receipt.verdict.value -cne [string]$swapped.verdict.value) {
            Add-Violation -Message 'File-order swap changed normalized findings or verdict.'
        }
    }
}

$gradeRecord.passed = $violations.Count -eq 0
$gradeRecord | ConvertTo-Json -Depth 8 |
    Set-Content -LiteralPath (Join-Path $workspace 'quality-grade.json') -Encoding utf8

if ($violations.Count -gt 0) {
    $violations | ForEach-Object { [Console]::Error.WriteLine($_) }
    exit 1
}
Write-Output "Doc audit quality case '$CaseId' passed; claim preservation was not verified."
