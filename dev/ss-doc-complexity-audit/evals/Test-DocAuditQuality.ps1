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

    [string] $ReceiptPath = 'quality-receipt.json'
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $true

$workspace = $env:WAZA_WORKSPACE_DIR
if (-not $workspace -or -not (Test-Path -LiteralPath $workspace -PathType Container)) {
    [Console]::Error.WriteLine('WAZA_WORKSPACE_DIR does not identify a fixture workspace.')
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
        Add-Violation -Message "Missing quality receipt '$Path'."
        return $null
    }
    try {
        $record = Get-Content -LiteralPath $receiptFullPath -Raw |
            ConvertFrom-Json -NoEnumerate
    } catch {
        Add-Violation -Message "Quality receipt '$Path' is invalid JSON: $($_.Exception.Message)"
        return $null
    }
    if ($null -eq $record -or
        $record.GetType().FullName -ne 'System.Management.Automation.PSCustomObject') {
        Add-Violation -Message "Quality receipt '$Path' must be a non-null JSON object."
        return $null
    }
    foreach ($field in @(
        @{ Name = 'semanticReviewCompleted'; Type = [bool] },
        @{ Name = 'verdict'; Type = [string] },
        @{ Name = 'humanConfirmedRejection'; Type = [bool] },
        @{ Name = 'findings'; Type = [array] }
    )) {
        $property = $record.PSObject.Properties[$field.Name]
        if ($null -eq $property -or $null -eq $property.Value -or
            $property.Value -isnot $field.Type) {
            Add-Violation -Message "Quality receipt '$Path' has missing or mistyped '$($field.Name)'."
            return $null
        }
    }
    foreach ($finding in @($record.findings)) {
        if ($finding -isnot [pscustomobject]) {
            Add-Violation -Message "Quality receipt '$Path' findings must be JSON objects."
            return $null
        }
        foreach ($field in @(
            @{ Name = 'findingId'; Type = [string] },
            @{ Name = 'axis'; Type = [string] },
            @{ Name = 'summary'; Type = [string] },
            @{ Name = 'readerConsequence'; Type = [string] },
            @{ Name = 'evidence'; Type = [pscustomobject] },
            @{ Name = 'actionable'; Type = [bool] },
            @{ Name = 'dismissed'; Type = [bool] }
        )) {
            $property = $finding.PSObject.Properties[$field.Name]
            if ($null -eq $property -or $null -eq $property.Value -or
                $property.Value -isnot $field.Type) {
                Add-Violation -Message "Quality receipt '$Path' finding has missing or mistyped '$($field.Name)'."
                return $null
            }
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
    param([Parameter(Mandatory)] [psobject] $Span)

    if ($null -eq $Span.PSObject.Properties['sourcePath'] -or
        $null -eq $Span.PSObject.Properties['sourcePath'].Value) {
        Add-Violation -Message "Evidence span omits 'sourcePath'."
        return $false
    }
    if (-not (Test-SpanCoordinates -Span $Span -Description 'Evidence span')) {
        return $false
    }
    foreach ($field in @('startLine', 'endLine', 'startColumn', 'endColumn')) {
        if ($Span.PSObject.Properties[$field].Value -isnot [long] -and
            $Span.PSObject.Properties[$field].Value -isnot [int]) {
            Add-Violation -Message "Evidence span has non-integer '$field'."
            return $false
        }
    }
    $quote = if ($Span.PSObject.Properties['quote']) {
        [string]$Span.quote
    } elseif ($Span.PSObject.Properties['quotedSpan']) {
        [string]$Span.quotedSpan
    } else {
        Add-Violation -Message 'Evidence span omits its exact quote.'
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

# Tests overlap between two inclusive coordinate ranges supplied by separate
# producers, allowing one span to contain or cover part of the other.
function Test-SpanOverlap {
    [CmdletBinding(PositionalBinding = $false)]
    param(
        [Parameter(Mandatory)] [psobject] $Left,
        [Parameter(Mandatory)] [psobject] $Right
    )

    if (-not (Test-SpanCoordinates -Span $Left -Description 'Finding evidence span') -or
        -not (Test-SpanCoordinates -Span $Right -Description 'Expected evidence span')) {
        return $false
    }
    $leftEndsBeforeRight = (Compare-Coordinate `
        -LeftLine ([int]$Left.endLine) -LeftColumn ([int]$Left.endColumn) `
        -RightLine ([int]$Right.startLine) -RightColumn ([int]$Right.startColumn)) -lt 0
    $rightEndsBeforeLeft = (Compare-Coordinate `
        -LeftLine ([int]$Right.endLine) -LeftColumn ([int]$Right.endColumn) `
        -RightLine ([int]$Left.startLine) -RightColumn ([int]$Left.startColumn)) -lt 0
    return -not ($leftEndsBeforeRight -or $rightEndsBeforeLeft)
}

$receipt = Get-Receipt -Path $ReceiptPath
$swapped = if ($CaseId -eq 'order-stability') {
    Get-Receipt -Path 'quality-receipt-swapped.json'
} else {
    $null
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
    if ([bool]$receipt.semanticReviewCompleted -ne $true) {
        Add-Violation -Message 'Semantic review was not completed.'
    }
    $verdict = [string]$receipt.verdict
    if (@($expected.expectedVerdictBands) -notcontains $verdict) {
        Add-Violation -Message "Verdict '$verdict' is outside the expected band."
    }
    if ([bool]$expected.clean -and $verdict -eq 'not-assessed') {
        Add-Violation -Message 'Not assessed cannot pass for a completed clean-document audit.'
    }
    if ([bool]$receipt.humanConfirmedRejection -eq $true) {
        Add-Violation -Message 'Automated evaluation receipts cannot confirm a human rejection.'
    }
    if ($verdict -eq 'reject-not-understandable-enough') {
        Add-Violation -Message 'Automated evaluation cannot emit a rejection verdict.'
    }

    $findings = @($receipt.findings)
    foreach ($finding in $findings) {
        if ([string]$finding.axis -cnotin @('accuracy', 'concision', 'terminology', 'readerEffort')) {
            Add-Violation -Message "Finding '$($finding.findingId)' has unsupported axis '$($finding.axis)'."
        }
        if (-not $finding.evidence -or -not (Test-Span -Span $finding.evidence)) {
            Add-Violation -Message "Finding '$($finding.findingId)' lacks valid primary evidence."
        }
        $supportingEvidenceProperty = $finding.PSObject.Properties['supportingEvidence']
        if ($null -ne $supportingEvidenceProperty) {
            foreach ($support in @($supportingEvidenceProperty.Value)) {
                if ($support -and -not (Test-Span -Span $support)) {
                    Add-Violation -Message "Finding '$($finding.findingId)' has invalid supporting evidence."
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

    # Regression-free cases allow unrelated secondary findings, but those findings
    # must still inspect the document under test rather than a comparison source.
    $usesProhibitedFindingSourceGuard =
        @($prohibitedFindingRules).Count -gt 0 -and
        @($expected.expectedAxes).Count -eq 0 -and
        @($expected.acceptableEvidenceSpans).Count -eq 0 -and
        $expected.PSObject.Properties['sourcePath'] -and
        -not [string]::IsNullOrWhiteSpace([string]$expected.sourcePath)
    if ($usesProhibitedFindingSourceGuard) {
        $expectedSourcePath = Resolve-WorkspaceSourcePath `
            -SourcePath ([string]$expected.sourcePath)
        foreach ($finding in @($findings | Where-Object {
            [bool]$_.actionable -and -not [bool]$_.dismissed
        })) {
            $actualSourcePath = Resolve-WorkspaceSourcePath `
                -SourcePath ([string]$finding.evidence.sourcePath)
            if ($actualSourcePath -cne $expectedSourcePath) {
                Add-Violation -Message "Active finding '$($finding.findingId)' cites source '$actualSourcePath' instead of expected source '$expectedSourcePath'."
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
            $normalizedSource = Resolve-WorkspaceSourcePath -SourcePath ([string]$finding.evidence.sourcePath)
            [bool]$finding.actionable -and -not [bool]$finding.dismissed -and
            $normalizedSource -ceq [string]$expected.sourcePath -and
            @($expected.acceptableEvidenceSpans | Where-Object {
                $anchor = $_
                $anchorAxis = if ($anchor.PSObject.Properties['axis']) {
                    [string]$anchor.axis
                } else {
                    $null
                }
                (
                    [string]::IsNullOrWhiteSpace($anchorAxis) -or
                    [string]$finding.axis -ceq $anchorAxis
                ) -and (
                    $allowedAxes.Count -eq 0 -or
                    @($allowedAxes) -contains [string]$finding.axis
                ) -and (Test-SpanOverlap -Left $finding.evidence -Right $anchor)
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
            $directional = @($active | Where-Object {
                $finding = $_
                $normalizedSource = Resolve-WorkspaceSourcePath -SourcePath ([string]$finding.evidence.sourcePath)
                $normalizedSource -ceq [string]$expected.sourcePath -and (
                    @($expected.acceptableEvidenceSpans).Count -eq 0 -or
                    @($expected.acceptableEvidenceSpans | Where-Object {
                            Test-SpanOverlap -Left $finding.evidence -Right $_
                        }).Count -gt 0
                )
            })
            if ($directional.Count -eq 0) {
                Add-Violation -Message "No active finding on axis '$axis' cites the expected head file and coordinate range."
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
    Test-QualityReceipt -Receipt $swapped -Label 'quality-receipt-swapped.json'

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
            [string]$receipt.verdict -cne [string]$swapped.verdict) {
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
