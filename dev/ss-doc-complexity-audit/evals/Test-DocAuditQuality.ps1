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

# Collects independent quality-contract failures so one receipt can expose
# malformed spans, unsupported axes, and verdict problems in the same run.
function Add-Violation {
    [CmdletBinding(PositionalBinding = $false)]
    param([Parameter(Mandatory)] [string] $Message)

    $violations.Add($Message)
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
        Get-Content -LiteralPath $receiptFullPath -Raw | ConvertFrom-Json
    } catch {
        Add-Violation -Message "Quality receipt '$Path' is invalid JSON: $($_.Exception.Message)"
        $null
    }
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

    $sourceFullPath = Join-Path $workspace $SourcePath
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

# Validates one evidence object's structure, coordinates, and exact source
# content before any semantic assertion can use it.
function Test-Span {
    [CmdletBinding(PositionalBinding = $false)]
    param([Parameter(Mandatory)] [psobject] $Span)

    foreach ($field in @('sourcePath', 'startLine', 'endLine', 'startColumn', 'endColumn')) {
        if (-not $Span.PSObject.Properties[$field]) {
            Add-Violation -Message "Evidence span omits '$field'."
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
    if ($null -ne $actual -and $actual -cne $quote) {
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

$receipt = Get-Receipt -Path $ReceiptPath
$gradeRecord = [ordered]@{
    caseId = $CaseId
    receiptPath = $ReceiptPath
    claimPreservationStatus = 'not_verified'
    passed = $false
}

if ($receipt) {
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
    if ($verdict -eq 'reject-not-understandable-enough' -and
        [bool]$receipt.humanConfirmedRejection -ne $true) {
        Add-Violation -Message 'Automated evaluation cannot emit an unconfirmed rejection verdict.'
    }

    $findings = @($receipt.findings)
    foreach ($finding in $findings) {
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

    foreach ($axis in @($expected.expectedAxes)) {
        $active = @($findings | Where-Object {
            [string]$_.axis -eq $axis -and [bool]$_.actionable -and -not [bool]$_.dismissed
        })
        if ($active.Count -eq 0) {
            Add-Violation -Message "No active finding exercises expected axis '$axis'."
        }
    }
    if ([bool]$expected.clean) {
        if (@($findings | Where-Object { [bool]$_.actionable -and -not [bool]$_.dismissed }).Count -gt 0) {
            Add-Violation -Message 'Clean invariance case contains an active actionable finding.'
        }
    }

    if (@($expected.acceptableEvidenceSpans).Count -gt 0 -and
        @($expected.expectedAxes).Count -gt 0) {
        $matchesHint = $false
        foreach ($finding in $findings) {
            $findingQuote = if ($finding.evidence.PSObject.Properties['quote']) {
                [string]$finding.evidence.quote
            } else {
                [string]$finding.evidence.quotedSpan
            }
            foreach ($hint in @($expected.acceptableEvidenceSpans)) {
                $hintQuote = [string]$hint.quote
                if ($findingQuote.Contains($hintQuote, [StringComparison]::Ordinal) -or
                    $hintQuote.Contains($findingQuote, [StringComparison]::Ordinal)) {
                    $matchesHint = $true
                }
            }
        }
        if (-not $matchesHint) {
            Add-Violation -Message 'No finding cites one of the case-specific acceptable evidence spans.'
        }
    }

    $documentPath = Join-Path $workspace 'document.md'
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

    if ($CaseId -eq 'order-stability') {
        $swapped = Get-Receipt -Path 'quality-receipt-swapped.json'
        if ($swapped) {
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
}

$gradeRecord.passed = $violations.Count -eq 0
$gradeRecord | ConvertTo-Json -Depth 8 |
    Set-Content -LiteralPath (Join-Path $workspace 'quality-grade.json') -Encoding utf8

if ($violations.Count -gt 0) {
    $violations | ForEach-Object { [Console]::Error.WriteLine($_) }
    exit 1
}
Write-Output "Doc audit quality case '$CaseId' passed; claim preservation was not verified."
