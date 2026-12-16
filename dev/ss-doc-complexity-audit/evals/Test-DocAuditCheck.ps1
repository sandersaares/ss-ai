#Requires -Version 7.6

<#
.SYNOPSIS
    Grades one isolated documentation-audit check fixture.
.DESCRIPTION
    Validates native audit state and its rendered report, verifies every exact
    evidence quote and coordinate, and matches one finding to manifest anchors.
#>

[CmdletBinding(PositionalBinding = $false)]
param(
    [string] $WorkspacePath,

    [Parameter(Mandatory)]
    [string] $ManifestPath,

    [Parameter(Mandatory)]
    [string] $CheckId,

    [string] $CaseId,

    [Parameter(Mandatory)]
    [ValidateSet('pass', 'fail')]
    [string] $ExpectedOutcome,

    [string] $OutputPath = 'audit-state\audit-state.json',

    [string] $ReportPath = 'report.md'
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $true

# Converts a path relative to the current directory while preserving an
# absolute caller-supplied path.
function Resolve-InputPath {
    [CmdletBinding(PositionalBinding = $false)]
    param([Parameter(Mandatory)] [string] $Path)

    if ([IO.Path]::IsPathRooted($Path)) {
        return [IO.Path]::GetFullPath($Path)
    }

    return [IO.Path]::GetFullPath((Join-Path (Get-Location) $Path))
}

# Selects the checkout build used by the grader, falling back to the installed
# command when this checkout has not built ss-ai.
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

# Converts only supported workspace-local spellings of document.md to the
# canonical manifest path used by native audit evidence.
function ConvertTo-CanonicalSourcePath {
    [CmdletBinding(PositionalBinding = $false)]
    param(
        [Parameter(Mandatory)] [string] $SourcePath,
        [Parameter(Mandatory)] [string] $WorkspacePath,
        [Parameter(Mandatory)] [string] $DocumentPath
    )

    $candidate = if ([IO.Path]::IsPathRooted($SourcePath)) {
        [IO.Path]::GetFullPath($SourcePath)
    } else {
        [IO.Path]::GetFullPath((Join-Path $WorkspacePath $SourcePath))
    }
    $documentFullPath = [IO.Path]::GetFullPath($DocumentPath)
    $comparison = if ($IsWindows) {
        [StringComparison]::OrdinalIgnoreCase
    } else {
        [StringComparison]::Ordinal
    }
    if ($candidate.Equals($documentFullPath, $comparison)) {
        return 'document.md'
    }

    return $SourcePath
}

# Compares inclusive source coordinates in reading order.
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

# Tests inclusive line-and-column overlap between spans in the same source.
function Test-Overlap {
    [CmdletBinding(PositionalBinding = $false)]
    param(
        [Parameter(Mandatory)] [psobject] $Left,
        [Parameter(Mandatory)] [psobject] $Right
    )

    $leftEndsFirst = (Compare-Coordinate `
        -LeftLine ([int]$Left.endLine) -LeftColumn ([int]$Left.endColumn) `
        -RightLine ([int]$Right.startLine) -RightColumn ([int]$Right.startColumn)) -lt 0
    $rightEndsFirst = (Compare-Coordinate `
        -LeftLine ([int]$Right.endLine) -LeftColumn ([int]$Right.endColumn) `
        -RightLine ([int]$Left.startLine) -RightColumn ([int]$Left.startColumn)) -lt 0

    return -not ($leftEndsFirst -or $rightEndsFirst)
}

# Counts whitespace-delimited words without counting Markdown punctuation as a
# separate word.
function Get-WordCount {
    [CmdletBinding(PositionalBinding = $false)]
    param([Parameter(Mandatory)] [string] $Text)

    return [regex]::Matches(
        $Text,
        "[\p{L}\p{N}]+(?:['’\-][\p{L}\p{N}]+)*"
    ).Count
}

# Tests whether two evidence spans select the same source range.
function Test-SameSpan {
    [CmdletBinding(PositionalBinding = $false)]
    param(
        [Parameter(Mandatory)] [psobject] $Left,
        [Parameter(Mandatory)] [psobject] $Right
    )

    return [string]$Left.sourcePath -ceq [string]$Right.sourcePath -and
        [int]$Left.startLine -eq [int]$Right.startLine -and
        [int]$Left.endLine -eq [int]$Right.endLine -and
        [int]$Left.startColumn -eq [int]$Right.startColumn -and
        [int]$Left.endColumn -eq [int]$Right.endColumn
}

# Returns either supported representation of an evidence span's exact text.
function Get-EvidenceQuote {
    [CmdletBinding(PositionalBinding = $false)]
    param([Parameter(Mandatory)] [psobject] $Span)

    $quoteProperty = $Span.PSObject.Properties['quote']
    if ($null -ne $quoteProperty) {
        return [string]$quoteProperty.Value
    }

    return [string]$Span.PSObject.Properties['quotedSpan'].Value
}

# Returns the exact inclusive source slice named by one verified span.
function Get-SourceSlice {
    [CmdletBinding(PositionalBinding = $false)]
    param(
        [Parameter(Mandatory)] [string] $DocumentPath,
        [Parameter(Mandatory)] [int] $StartLine,
        [Parameter(Mandatory)] [int] $EndLine,
        [Parameter(Mandatory)] [int] $StartColumn,
        [Parameter(Mandatory)] [int] $EndColumn
    )

    $lines = [IO.File]::ReadAllLines($DocumentPath)
    if ($StartLine -lt 1 -or $EndLine -lt $StartLine -or $EndLine -gt $lines.Count) {
        throw "Span lines are outside document.md: $StartLine-$EndLine."
    }
    if ($StartColumn -lt 1 -or $EndColumn -lt 1 -or
        ($StartLine -eq $EndLine -and $EndColumn -lt $StartColumn)) {
        throw "Span columns are invalid: $StartColumn-$EndColumn."
    }

    if ($StartLine -eq $EndLine) {
        $line = $lines[$StartLine - 1]
        if ($EndColumn -gt $line.Length) {
            throw "Span exceeds line $StartLine."
        }
        return $line.Substring($StartColumn - 1, $EndColumn - $StartColumn + 1)
    }

    $first = $lines[$StartLine - 1]
    $last = $lines[$EndLine - 1]
    if ($StartColumn -gt $first.Length -or $EndColumn -gt $last.Length) {
        throw "Multi-line span exceeds an endpoint line."
    }

    $parts = [Collections.Generic.List[string]]::new()
    $null = $parts.Add($first.Substring($StartColumn - 1))
    for ($lineIndex = $StartLine + 1; $lineIndex -lt $EndLine; $lineIndex++) {
        $null = $parts.Add($lines[$lineIndex - 1])
    }
    $null = $parts.Add($last.Substring(0, $EndColumn))
    return $parts -join "`n"
}

# Verifies the schema location fields and exact quote for one evidence span.
function Test-EvidenceSpan {
    [CmdletBinding(PositionalBinding = $false)]
    param(
        [Parameter(Mandatory)] [psobject] $Span,
        [Parameter(Mandatory)] [string] $DocumentPath,
        [Parameter(Mandatory)] [string] $Description
    )

    $expectedProperties = @(
        'sourcePath', 'startLine', 'endLine', 'startColumn', 'endColumn'
    )
    foreach ($name in $expectedProperties) {
        $property = $Span.PSObject.Properties[$name]
        if ($null -eq $property -or $null -eq $property.Value) {
            throw "$Description omits '$name'."
        }
    }

    $quoteProperty = $Span.PSObject.Properties['quote']
    $quotedSpanProperty = $Span.PSObject.Properties['quotedSpan']
    if (($null -eq $quoteProperty) -eq ($null -eq $quotedSpanProperty)) {
        throw "$Description must contain exactly one of 'quote' or 'quotedSpan'."
    }
    $quote = if ($null -ne $quoteProperty) {
        [string]$quoteProperty.Value
    } else {
        [string]$quotedSpanProperty.Value
    }
    if ([string]::IsNullOrWhiteSpace($quote)) {
        throw "$Description has an empty quote."
    }
    $normalizedSourcePath = ConvertTo-CanonicalSourcePath `
        -SourcePath ([string]$Span.sourcePath) `
        -WorkspacePath (Split-Path -Parent $DocumentPath) `
        -DocumentPath $DocumentPath
    $Span.sourcePath = $normalizedSourcePath
    if ($normalizedSourcePath -cne 'document.md') {
        throw "$Description sourcePath must be 'document.md'."
    }

    foreach ($name in @('startLine', 'endLine', 'startColumn', 'endColumn')) {
        $value = $Span.PSObject.Properties[$name].Value
        if ($value -isnot [long] -and $value -isnot [int]) {
            throw "$Description '$name' must be an integer."
        }
    }

    $slice = Get-SourceSlice -DocumentPath $DocumentPath `
        -StartLine ([int]$Span.startLine) `
        -EndLine ([int]$Span.endLine) `
        -StartColumn ([int]$Span.startColumn) `
        -EndColumn ([int]$Span.endColumn)
    if ($slice -cne ($quote -replace '\r\n?', "`n")) {
        throw "$Description quote does not match its declared range."
    }
}

try {
    if ([string]::IsNullOrWhiteSpace($WorkspacePath)) {
        $WorkspacePath = $env:WAZA_WORKSPACE_DIR
    }
    if ([string]::IsNullOrWhiteSpace($WorkspacePath)) {
        $WorkspacePath = $env:WAZA_WORKSPACE
    }
    if ([string]::IsNullOrWhiteSpace($WorkspacePath) -or
        -not (Test-Path -LiteralPath $WorkspacePath -PathType Container)) {
        throw 'WorkspacePath or WAZA_WORKSPACE_DIR must identify a workspace.'
    }

    $workspaceFullPath = [IO.Path]::GetFullPath($WorkspacePath)
    $manifestFullPath = Resolve-InputPath -Path $ManifestPath
    $manifest = Get-Content -LiteralPath $manifestFullPath -Raw |
        ConvertFrom-Json -NoEnumerate
    $resolvedCaseId = if ([string]::IsNullOrWhiteSpace($CaseId)) {
        $CheckId
    } else {
        $CaseId
    }
    $check = @($manifest.checks | Where-Object {
        ($entryCaseId = if ($_.PSObject.Properties['caseId']) {
            [string]$_.caseId
        } else {
            [string]$_.checkId
        }) -ceq $resolvedCaseId -and
            [string]$_.checkId -ceq $CheckId
    })
    if ($check.Count -ne 1) {
        throw "CaseId '$resolvedCaseId' and CheckId '$CheckId' do not identify exactly one manifest check."
    }
    $expectedCheck = $check[0]

    $outputFullPath = if ([IO.Path]::IsPathRooted($OutputPath)) {
        [IO.Path]::GetFullPath($OutputPath)
    } else {
        [IO.Path]::GetFullPath((Join-Path $workspaceFullPath $OutputPath))
    }
    $documentPath = Join-Path $workspaceFullPath 'document.md'
    if (-not (Test-Path -LiteralPath $documentPath -PathType Leaf)) {
        throw "Workspace is missing 'document.md'."
    }
    if (-not (Test-Path -LiteralPath $outputFullPath -PathType Leaf)) {
        throw "Workspace is missing '$OutputPath'."
    }
    $reportFullPath = if ([IO.Path]::IsPathRooted($ReportPath)) {
        [IO.Path]::GetFullPath($ReportPath)
    } else {
        [IO.Path]::GetFullPath((Join-Path $workspaceFullPath $ReportPath))
    }
    if (-not (Test-Path -LiteralPath $reportFullPath -PathType Leaf) -or
        [string]::IsNullOrWhiteSpace((Get-Content -LiteralPath $reportFullPath -Raw))) {
        throw "Workspace is missing a non-empty '$ReportPath'."
    }

    $outputJson = Get-Content -LiteralPath $outputFullPath -Raw
    $jsonDocument = [Text.Json.JsonDocument]::Parse($outputJson)
    try {
        $root = $jsonDocument.RootElement
        if ($root.ValueKind -ne [Text.Json.JsonValueKind]::Object) {
            throw 'audit-state.json must contain one JSON object.'
        }

        $checksRunElement = [Text.Json.JsonElement]::new()
        foreach ($field in @(
            @{ Name = 'stateVersion'; Kind = [Text.Json.JsonValueKind]::Number },
            @{ Name = 'comparison'; Kind = [Text.Json.JsonValueKind]::Object },
            @{ Name = 'readingUnits'; Kind = [Text.Json.JsonValueKind]::Array },
            @{ Name = 'supportingSources'; Kind = [Text.Json.JsonValueKind]::Array },
            @{ Name = 'semanticReviewStatus'; Kind = [Text.Json.JsonValueKind]::String },
            @{ Name = 'checksRun'; Kind = [Text.Json.JsonValueKind]::Array },
            @{ Name = 'findings'; Kind = [Text.Json.JsonValueKind]::Array },
            @{ Name = 'feedback'; Kind = [Text.Json.JsonValueKind]::Array },
            @{ Name = 'verdict'; Kind = [Text.Json.JsonValueKind]::Object },
            @{ Name = 'diagnostics'; Kind = [Text.Json.JsonValueKind]::Array }
        )) {
            $element = [Text.Json.JsonElement]::new()
            if (-not $root.TryGetProperty($field.Name, [ref]$element) -or
                $element.ValueKind -ne $field.Kind) {
                throw "AuditState field '$($field.Name)' must be JSON $($field.Kind.ToString().ToLowerInvariant())."
            }
        }

        $stateVersionElement = [Text.Json.JsonElement]::new()
        if (-not $root.TryGetProperty('stateVersion', [ref]$stateVersionElement) -or
            $stateVersionElement.ValueKind -ne [Text.Json.JsonValueKind]::Number -or
            $stateVersionElement.GetInt32() -ne 3) {
            throw 'stateVersion must be 3.'
        }
        $semanticReviewElement = [Text.Json.JsonElement]::new()
        if (-not $root.TryGetProperty(
                'semanticReviewStatus',
                [ref]$semanticReviewElement
            ) -or
            $semanticReviewElement.ValueKind -ne [Text.Json.JsonValueKind]::String -or
            $semanticReviewElement.GetString() -cne 'completed') {
            throw "semanticReviewStatus must be 'completed'."
        }
    } finally {
        $jsonDocument.Dispose()
    }

    $record = $outputJson | ConvertFrom-Json -NoEnumerate
    if ($record -isnot [pscustomobject]) {
        throw 'audit-state.json must contain one JSON object.'
    }
    if (-not (Get-Member -InputObject $record -Name verdict -MemberType NoteProperty) -or
        $record.verdict -isnot [pscustomobject] -or
        -not $record.verdict.PSObject.Properties['value']) {
        throw 'verdict.value is required.'
    }
    $ssAi = Resolve-SsAi
    $stateDirectory = Split-Path -Parent $outputFullPath
    $previousNativePreference = $PSNativeCommandUseErrorActionPreference
    try {
        $PSNativeCommandUseErrorActionPreference = $false
        $renderReceipt = & $ssAi doc-audit render-report `
            --state-directory $stateDirectory 2>&1
        $renderExitCode = $LASTEXITCODE
    } finally {
        $PSNativeCommandUseErrorActionPreference = $previousNativePreference
    }
    if ($renderExitCode -ne 0) {
        throw "ss-ai could not render audit state: $($renderReceipt -join [Environment]::NewLine)"
    }
    $renderedReport = (($renderReceipt | Out-String) | ConvertFrom-Json).report
    $submittedReport = Get-Content -LiteralPath $reportFullPath -Raw
    if ($submittedReport -cne [string]$renderedReport) {
        throw "'$ReportPath' does not exactly match ss-ai doc-audit render-report."
    }
    $checksRun = @($record.checksRun)
    if ($checksRun.Count -ne 1 -or [string]$checksRun[0] -cne $CheckId) {
        throw "checksRun must contain only '$CheckId'."
    }
    if ($record.findings -isnot [array] -or
        @($record.findings | Where-Object { $_ -isnot [pscustomobject] }).Count -gt 0) {
        throw 'findings must be a JSON array of objects.'
    }

    $findings = @($record.findings)
    $verified = [Collections.Generic.List[psobject]]::new()
    foreach ($finding in $findings) {
        foreach ($field in @(
            'findingId', 'checkId', 'axis', 'summary', 'readerConsequence', 'evidence'
        )) {
            if (-not $finding.PSObject.Properties[$field] -or
                $null -eq $finding.PSObject.Properties[$field].Value) {
                throw "A finding omits '$field'."
            }
        }
        if ([string]$finding.checkId -cne $CheckId) {
            throw "Finding checkId must be '$CheckId'."
        }
        if ([string]$finding.axis -cne [string]$expectedCheck.axis) {
            throw "Finding axis must be '$($expectedCheck.axis)'."
        }
        if ([string]::IsNullOrWhiteSpace([string]$finding.findingId) -or
            [string]::IsNullOrWhiteSpace([string]$finding.summary) -or
            [string]::IsNullOrWhiteSpace([string]$finding.readerConsequence)) {
            throw 'findingId, summary, and readerConsequence must be non-empty.'
        }
        $canonicalTerm = if ($finding.PSObject.Properties['canonicalTerm']) {
            [string]$finding.canonicalTerm
        } else {
            ''
        }
        $provisionalConcept = $finding.PSObject.Properties['provisionalConcept']
        if ([string]$expectedCheck.axis -ceq 'terminology' -and
            ($null -eq $provisionalConcept -or $null -eq $provisionalConcept.Value) -and
            [string]::IsNullOrWhiteSpace($canonicalTerm)) {
            throw 'Terminology findings require canonicalTerm or provisionalConcept.'
        }
        $humanConfirmedRejection = $finding.PSObject.Properties['humanConfirmedRejection']
        if ($null -ne $humanConfirmedRejection -and
            $null -ne $humanConfirmedRejection.Value) {
            throw 'Automated check findings cannot set humanConfirmedRejection.'
        }
        Test-EvidenceSpan -Span $finding.evidence -DocumentPath $documentPath `
            -Description 'Primary evidence'

        $supporting = [Collections.Generic.List[psobject]]::new()
        if ($finding.PSObject.Properties['supportingEvidence']) {
            if ($finding.supportingEvidence -isnot [array]) {
                throw 'supportingEvidence must be an array.'
            }
            foreach ($span in @($finding.supportingEvidence)) {
                if ($span -isnot [pscustomobject]) {
                    throw 'supportingEvidence entries must be objects.'
                }
                Test-EvidenceSpan -Span $span -DocumentPath $documentPath `
                    -Description 'Supporting evidence'
                if ((Test-SameSpan -Left $finding.evidence -Right $span) -or
                    ([string]$span.sourcePath -ceq [string]$finding.evidence.sourcePath -and
                        ((Get-EvidenceQuote -Span $span) -ceq
                            (Get-EvidenceQuote -Span $finding.evidence)))) {
                    throw 'Supporting evidence must not duplicate primary evidence.'
                }
                $null = $supporting.Add($span)
            }
        }

        $null = $verified.Add([pscustomobject]@{
            Finding = $finding
            Supporting = @($supporting)
        })
    }

    if ($ExpectedOutcome -ceq 'pass') {
        if ($findings.Count -ne 0) {
            throw 'Expected pass requires zero findings.'
        }
        if ([string]$record.verdict.value -cne 'no-material-issue-found') {
            throw "Expected pass requires verdict.value 'no-material-issue-found'."
        }
        exit 0
    }

    if ($findings.Count -ne 1) {
        throw 'Expected fail requires exactly one finding.'
    }
    if ([string]$record.verdict.value -cne 'targeted-edits-needed') {
        throw "Expected fail requires verdict.value 'targeted-edits-needed'."
    }

    $item = $verified[0]
    $primary = $item.Finding.evidence
    $supportingSpans = @($item.Supporting)
    $primaryAnchor = $expectedCheck.primaryAnchor
    $primaryMatches = [string]$primary.sourcePath -ceq [string]$primaryAnchor.path -and
        (Test-Overlap -Left $primary -Right $primaryAnchor)

    $supportingAnchors = [Collections.Generic.List[psobject]]::new()
    $singleSupportingAnchor = $expectedCheck.PSObject.Properties['supportingAnchor']
    if ($null -ne $singleSupportingAnchor) {
        $null = $supportingAnchors.Add($singleSupportingAnchor.Value)
    }
    $multipleSupportingAnchors =
        $expectedCheck.PSObject.Properties['supportingAnchors']
    if ($null -ne $multipleSupportingAnchors) {
        foreach ($anchor in @($multipleSupportingAnchors.Value)) {
            $null = $supportingAnchors.Add($anchor)
        }
    }
    $reverseMatches = $false
    if ($supportingAnchors.Count -gt 0) {
        $supportingMatchByAnchor = @($supportingAnchors | ForEach-Object {
            $anchor = $_
            @($supportingSpans | Where-Object {
                -not (Test-SameSpan -Left $primary -Right $_) -and
                    [string]$_.sourcePath -ceq [string]$anchor.path -and
                    (Test-Overlap -Left $_ -Right $anchor)
            }).Count -gt 0
        })
        $requireAllSupporting = $expectedCheck.PSObject.Properties[
            'requireAllSupportingAnchors'
        ] -and [bool]$expectedCheck.requireAllSupportingAnchors
        $supportingMatches = if ($requireAllSupporting) {
            @($supportingMatchByAnchor | Where-Object { -not $_ }).Count -eq 0
        } else {
            @($supportingMatchByAnchor | Where-Object { $_ }).Count -gt 0
        }

        if ([bool]$expectedCheck.allowReversedOrientation) {
            $primaryMatchesAnchor = $primaryMatches
            $reversePrimaryMatches = @($supportingAnchors | Where-Object {
                [string]$primary.sourcePath -ceq [string]$_.path -and
                    (Test-Overlap -Left $primary -Right $_)
            }).Count -gt 0
            $reverseMatches = $reversePrimaryMatches -and @(
                $supportingSpans | Where-Object {
                    -not (Test-SameSpan -Left $primary -Right $_) -and
                    [string]$_.sourcePath -ceq [string]$primaryAnchor.path -and
                        (Test-Overlap -Left $_ -Right $primaryAnchor)
                }
            ).Count -gt 0
            $primaryMatches = $primaryMatchesAnchor -and $supportingMatches
        } elseif (-not ($primaryMatches -and $supportingMatches)) {
            throw 'Finding primary/supporting evidence does not match the manifest orientation.'
        }
    }

    if (-not $primaryMatches -and -not $reverseMatches) {
        throw 'Finding primary evidence does not overlap the manifest primary anchor.'
    }
    exit 0
} catch {
    [Console]::Error.WriteLine("Check grader failed: $($_.Exception.Message)")
    exit 1
}
