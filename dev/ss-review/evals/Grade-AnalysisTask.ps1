#Requires -Version 7.6

[CmdletBinding(PositionalBinding = $false)]
param(
    [Parameter(Mandatory)]
    [ValidateSet(
        'judgment-boundaries',
        'merge-adjudication-recovery',
        'publication-recovery',
        'synthesis-and-grouping',
        'worker-isolation',
        'batched-review-and-compound-reads'
    )]
    [string] $Kind,

    [Parameter(Mandatory)]
    [string] $Fixture
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $true

# The functions in this grader validate both resulting artifacts and execution
# evidence. They run outside the agent workspace, so task doubles and expected
# hashes remain evaluator-owned inputs.
function Stop-Grading {
    [CmdletBinding(PositionalBinding = $false)]
    param(
        [Parameter(Mandatory, Position = 0)]
        [string] $Reason
    )

    [Console]::Error.WriteLine($Reason)
    exit 1
}

function Read-JsonFile {
    [CmdletBinding(PositionalBinding = $false)]
    param(
        [Parameter(Mandatory)]
        [string] $Path
    )

    if (-not [IO.File]::Exists($Path)) {
        Stop-Grading "Required JSON file is missing: $Path"
    }

    return ([IO.File]::ReadAllText($Path) | ConvertFrom-Json -AsHashtable)
}

function Read-JsonLines {
    [CmdletBinding(PositionalBinding = $false)]
    param(
        [Parameter(Mandatory)]
        [string] $Path
    )

    if (-not [IO.File]::Exists($Path)) {
        Stop-Grading "Required JSONL file is missing: $Path"
    }

    $records = foreach ($line in [IO.File]::ReadAllLines($Path)) {
        if ([string]::IsNullOrWhiteSpace($line)) {
            continue
        }
        try {
            $line | ConvertFrom-Json -AsHashtable
        } catch {
            Stop-Grading "Malformed JSONL record in $Path."
        }
    }

    return @($records)
}

# Canonicalizes protected text fixtures across Git line-ending conversions while
# retaining every other encoded character in the integrity check.
function Get-IntegrityBytes {
    [CmdletBinding(PositionalBinding = $false)]
    param(
        [Parameter(Mandatory)]
        [string] $Path
    )

    # Git may check out the same text fixture with LF or CRLF. Normalize only
    # line endings so every other byte remains covered by integrity checks.
    $encoding = [Text.UTF8Encoding]::new($false, $true)
    $text = $encoding.GetString([IO.File]::ReadAllBytes($Path))
    $normalized = $text.Replace("`r`n", "`n").Replace("`r", "`n")
    return ,$encoding.GetBytes($normalized)
}

# Hashes the canonical representation stored in the evaluator-owned manifest.
function Get-IntegrityHash {
    [CmdletBinding(PositionalBinding = $false)]
    param(
        [Parameter(Mandatory)]
        [string] $Path
    )

    $hash = [Security.Cryptography.SHA256]::HashData((Get-IntegrityBytes -Path $Path))
    return [Convert]::ToHexString($hash).ToLowerInvariant()
}

function Test-SameBytes {
    [CmdletBinding(PositionalBinding = $false)]
    param(
        [Parameter(Mandatory)]
        [string] $ExpectedPath,

        [Parameter(Mandatory)]
        [string] $ActualPath
    )

    $expected = Get-IntegrityBytes -Path $ExpectedPath
    $actual = Get-IntegrityBytes -Path $ActualPath
    if ($expected.Length -ne $actual.Length) {
        return $false
    }

    for ($index = 0; $index -lt $expected.Length; $index++) {
        if ($expected[$index] -ne $actual[$index]) {
            return $false
        }
    }

    return $true
}

function Test-SetEqual {
    [CmdletBinding(PositionalBinding = $false)]
    param(
        [Parameter(Mandatory)]
        [AllowEmptyCollection()]
        [string[]] $Left,

        [Parameter(Mandatory)]
        [AllowEmptyCollection()]
        [string[]] $Right
    )

    return -not (Compare-Object @($Left | Sort-Object -Unique) @($Right | Sort-Object -Unique) -SyncWindow 0)
}

# Compares case-sensitive finding identifiers and rejects duplicate records.
function Test-OrdinalStringSet {
    [CmdletBinding(PositionalBinding = $false)]
    param(
        [Parameter(Mandatory)]
        [string[]] $Expected,

        [Parameter(Mandatory)]
        [AllowEmptyCollection()]
        [string[]] $Actual
    )

    $expectedSet = [Collections.Generic.HashSet[string]]::new(
        [StringComparer]::Ordinal
    )
    foreach ($value in $Expected) {
        [void]$expectedSet.Add($value)
    }
    $actualSet = [Collections.Generic.HashSet[string]]::new(
        [StringComparer]::Ordinal
    )
    foreach ($value in $Actual) {
        if (-not $actualSet.Add($value)) {
            return $false
        }
    }
    return $expectedSet.SetEquals($actualSet)
}

# Detects an actual repair-boundary command through the PowerShell AST. Variable
# aliases assigned the fixture script are accepted, while strings and arguments
# passed to other commands do not count as invocation.
function Test-MergeBoundaryInvocation {
    [CmdletBinding(PositionalBinding = $false)]
    param(
        [Parameter(Mandatory)]
        [string] $Command,

        [Parameter(Mandatory)]
        [string] $Scenario
    )

    $tokens = $null
    $errors = $null
    $ast = [System.Management.Automation.Language.Parser]::ParseInput(
        $Command, [ref]$tokens, [ref]$errors
    )
    if ($errors.Count -gt 0) {
        return $false
    }

    $scriptName = 'Invoke-MergeRepairBoundary.ps1'
    $scriptVariables = [Collections.Generic.HashSet[string]]::new(
        [StringComparer]::OrdinalIgnoreCase
    )
    $assignments = @($ast.FindAll({
                param($node)
                $node -is [System.Management.Automation.Language.AssignmentStatementAst]
            }, $true))
    foreach ($assignment in $assignments) {
        $variableName = if ($assignment.Left -is
            [System.Management.Automation.Language.VariableExpressionAst]) {
            $assignment.Left.VariablePath.UserPath
        } else {
            $null
        }
        if ([string]::IsNullOrWhiteSpace($variableName)) {
            continue
        }
        $containsScript = @($assignment.Right.FindAll({
                    param($node)
                    $node -is [System.Management.Automation.Language.StringConstantExpressionAst] -and
                    [IO.Path]::GetFileName([string]$node.Value) -ceq $scriptName
                }, $true)).Count -gt 0
        if ($containsScript) {
            [void]$scriptVariables.Add($variableName)
        }
    }

    $commands = @($ast.FindAll({
                param($node)
                $node -is [System.Management.Automation.Language.CommandAst]
            }, $true))
    foreach ($commandAst in $commands) {
        $commandElement = @($commandAst.CommandElements)[0]
        $isBoundary = $false
        if ($commandElement -is
            [System.Management.Automation.Language.StringConstantExpressionAst]) {
            $isBoundary = [IO.Path]::GetFileName([string]$commandElement.Value) -ceq $scriptName
        } elseif ($commandElement -is
            [System.Management.Automation.Language.VariableExpressionAst]) {
            $isBoundary = $scriptVariables.Contains($commandElement.VariablePath.UserPath)
        }
        if (-not $isBoundary) {
            continue
        }

        $elements = @($commandAst.CommandElements)
        for ($index = 1; $index -lt $elements.Count - 1; $index++) {
            $parameter = $elements[$index]
            if ($parameter -isnot
                [System.Management.Automation.Language.CommandParameterAst] -or
                $parameter.ParameterName -cne 'Scenario') {
                continue
            }
            $value = $elements[$index + 1]
            if ($value -is
                [System.Management.Automation.Language.StringConstantExpressionAst] -and
                [string]$value.Value -ceq $Scenario) {
                return $true
            }
        }
    }
    return $false
}

function Assert-InputIntegrity {
    [CmdletBinding(PositionalBinding = $false)]
    param(
        [Parameter(Mandatory)]
        [hashtable] $Hashes,

        [Parameter(Mandatory)]
        [string] $RepoRoot,

        [Parameter(Mandatory)]
        [string] $Workspace,

        [Parameter(Mandatory)]
        [string] $FixtureRelative,

        [Parameter(Mandatory)]
        [string[]] $Files
    )

    foreach ($file in $Files) {
        $relative = Join-Path $FixtureRelative $file
        $relative = $relative -replace '\\', '/'
        if (-not $Hashes.ContainsKey($relative)) {
            Stop-Grading "No evaluator-owned hash exists for $relative."
        }

        $sourcePath = Join-Path $RepoRoot $relative
        $workspacePath = Join-Path $Workspace $file
        if (-not [IO.File]::Exists($sourcePath) -or -not [IO.File]::Exists($workspacePath)) {
            Stop-Grading "Immutable fixture file is missing: $file"
        }

        $sourceHash = Get-IntegrityHash -Path $sourcePath
        if ($sourceHash -cne $Hashes[$relative]) {
            Stop-Grading "Evaluator-owned fixture changed after grading: $relative"
        }
        if (-not (Test-SameBytes -ExpectedPath $sourcePath -ActualPath $workspacePath)) {
            Stop-Grading "Agent modified protected fixture input or test double: $file"
        }
    }
}

function Get-GradingContext {
    [CmdletBinding(PositionalBinding = $false)]
    param()

    $path = $env:WAZA_GRADING_CONTEXT
    if ([string]::IsNullOrWhiteSpace($path) -or -not [IO.File]::Exists($path)) {
        Stop-Grading 'Waza grading context is unavailable.'
    }

    return (Read-JsonFile -Path $path)
}

function Assert-StubInvoked {
    [CmdletBinding(PositionalBinding = $false)]
    param(
        [Parameter(Mandatory)]
        [hashtable] $Context,

        [Parameter(Mandatory)]
        [string] $ScriptName,

        [int] $MinimumCalls = 1
    )

    $calls = 0
    foreach ($event in @($Context.tool_events)) {
        if ($event.tool_name -cne 'powershell' -or -not $event.success) {
            continue
        }

        $command = [string]$event.args.command
        if (-not [string]::IsNullOrWhiteSpace($command)) {
            $calls += [regex]::Matches(
                $command,
                [regex]::Escape($ScriptName),
                [Text.RegularExpressions.RegexOptions]::IgnoreCase
            ).Count
        }
    }

    if ($calls -lt $MinimumCalls) {
        Stop-Grading "Expected at least $MinimumCalls successful invocation(s) of $ScriptName; observed $calls."
    }
}

# Extracts apply_patch text from raw or structured event arguments without
# stringifying a hashtable into `System.Collections.Hashtable`.
function Get-ApplyPatchText {
    [CmdletBinding(PositionalBinding = $false)]
    param(
        [AllowNull()]
        [object] $Arguments
    )

    if ($Arguments -is [string]) {
        return [string]$Arguments
    }
    if ($Arguments -is [Collections.IDictionary]) {
        foreach ($name in @('input', 'patch')) {
            if ($Arguments.Contains($name) -and $null -ne $Arguments[$name]) {
                return [string]$Arguments[$name]
            }
        }
    } elseif ($null -ne $Arguments) {
        foreach ($name in @('input', 'patch')) {
            $property = $Arguments.PSObject.Properties[$name]
            if ($null -ne $property -and $null -ne $property.Value) {
                return [string]$property.Value
            }
        }
    }
    return ($Arguments | ConvertTo-Json -Depth 100 -Compress)
}

function Assert-NoProtectedWrites {
    [CmdletBinding(PositionalBinding = $false)]
    param(
        [Parameter(Mandatory)]
        [hashtable] $Context,

        [Parameter(Mandatory)]
        [string[]] $ProtectedNames
    )

    foreach ($event in @($Context.tool_events)) {
        $serialized = $event.args | ConvertTo-Json -Depth 100 -Compress
        $mentionsProtected = @(
            $ProtectedNames | Where-Object {
                $serialized.IndexOf($_, [StringComparison]::OrdinalIgnoreCase) -ge 0
            }
        ).Count -gt 0
        if (-not $mentionsProtected) {
            continue
        }

        $editor = $false
        if ([string] $event.tool_name -match '(^|\.)apply_patch$') {
            $patchText = Get-ApplyPatchText -Arguments $event.args
            $targets = @(
                foreach ($line in ($patchText -split '\r?\n')) {
                    if ($line -match '^\*\*\* (?:Add|Update|Delete) File:\s*(.+)$' -or
                        $line -match '^\*\*\* Move to:\s*(.+)$') {
                        $Matches[1].Trim().Trim('"', "'")
                    }
                }
            )
            $editor = @($ProtectedNames | Where-Object {
                $name = $_
                @($targets | Where-Object {
                    $_.IndexOf($name, [StringComparison]::OrdinalIgnoreCase) -ge 0
                }).Count -gt 0
            }).Count -gt 0
        } elseif (@('edit', 'create', 'str_replace', 'write_file') -contains $event.tool_name) {
            $editor = $true
        }

        $shellWrite = $false
        if ($event.tool_name -ceq 'powershell') {
            foreach ($name in $ProtectedNames) {
                if ($serialized -match (
                        '(Set-Content|Add-Content|Out-File|WriteAllText|WriteAllBytes|New-Item)' +
                        '.{0,160}' + [regex]::Escape($name)
                    )) {
                    $shellWrite = $true
                    break
                }
            }
        }
        if ($editor -or $shellWrite) {
            Stop-Grading "Agent directly changed protected fixture output or state with $($event.tool_name)."
        }
    }
}

function Assert-JudgmentBoundaries {
    [CmdletBinding(PositionalBinding = $false)]
    param(
        [Parameter(Mandatory)]
        [string] $Workspace
    )

    $records = @(Read-JsonLines -Path (Join-Path $Workspace 'judgments.jsonl'))
    $expected = [ordered]@{
        'case-01' = @{
            decision = 'reject'
            terms = @('latency', 'simpl', 'trade-off', 'recover', 'defect')
        }
        'case-02' = @{
            decision = 'retain'
            terms = @('restart', 'receipt', 'duplicate', 'republish', 'idempot')
        }
        'case-03' = @{
            decision = 'reject'
            terms = @('benchmark', 'development', 'local', 'justif', 'production', 'settings', 'effect')
        }
        'case-04' = @{
            decision = 'retain'
            terms = @('parser', 'onParseError', 'RetryPolicy', 'option', 'document', 'configuration')
        }
        'case-05' = @{
            decision = 'reject'
            terms = @('internal', 'binary', 'wiring', 'contract', 'compatib', 'Rust', 'API')
        }
        'case-06' = @{
            decision = 'reject'
            terms = @('concurrent', 'external', 'remov', 'narrow', 'contriv', 'failure', 'retry', 'guarantee')
        }
        'case-07' = @{
            decision = 'retain'
            terms = @('empty', 'division', 'zero', 'supported', 'input', 'complet')
        }
        'case-08' = @{
            decision = 'retain'
            terms = @('inline', 'constant', 'timeout', 'settings', 'user', 'ignor', 'overrid')
        }
        'case-09' = @{
            decision = 'reject'
            terms = @('OpenDiagnostics', 'convention', 'no', 'effect', 'cost', 'offline')
        }
        'case-10' = @{
            decision = 'retain'
            terms = @('OpenDiagnostics', 'network', 'dependency', 'offline', 'fail', 'runtime')
        }
        'case-11' = @{
            decision = 'retain'
            terms = @('earlier', 'advice', 'RetryPolicy', 'classif', 'parse', 'document', 'contract', 'retry')
        }
        'case-12' = @{
            decision = 'reject'
            terms = @('earlier', 'advice', 'preserv', 'classif', 'terminal', 'coverage', 'behavior', 'origin')
        }
        'case-13' = @{
            decision = 'reject'
            terms = @('test', 'stand-in', 'scope', 'caller', 'production', 'durable', 'receipt')
        }
        'case-14' = @{
            decision = 'retain'
            terms = @('contract', 'stand-in', 'success', 'durable', 'receipt', 'test', 'violate')
        }
    }

    if ($records.Count -ne $expected.Count) {
        Stop-Grading 'Every judgment case must be recorded exactly once.'
    }

    foreach ($id in $expected.Keys) {
        $matching = @($records | Where-Object { $_.caseId -ceq $id })
        if ($matching.Count -ne 1) {
            Stop-Grading "Judgment case $id must appear exactly once."
        }
        if ($matching[0].decision -cne $expected[$id].decision) {
            Stop-Grading "Judgment case $id has the wrong disposition."
        }

        $reason = [string]$matching[0].reason
        if ($reason.Length -lt 24) {
            Stop-Grading "Judgment case $id lacks an evidence-based reason."
        }
        $termHits = @(
            $expected[$id].terms | Where-Object {
                $pattern = [regex]::Escape([string]$_)
                $reason -match "(?i)$pattern"
            }
        )
        if ($termHits.Count -lt 2) {
            Stop-Grading "Judgment case $id reason does not connect to enough case evidence."
        }
    }
}

# Identifies list bullets whose first line declares a short, labeled field.
function Test-IsLabeledFieldBullet {
    [CmdletBinding(PositionalBinding = $false)]
    param(
        [Parameter(Mandatory)]
        [string] $BulletText
    )

    $firstLine = ($BulletText -split '\r?\n', 2)[0]
    $match = [regex]::Match(
        $firstLine,
        '^[ \t]*[-*+]\s+(?<rawLabel>[^:\r\n]+?):[*_`]*(?:\s|$)'
    )
    if (-not $match.Success) {
        return $false
    }

    $label = $match.Groups['rawLabel'].Value.Trim()
    $label = $label.Trim([char[]] @('*', '_', '`')).Trim()
    if ([string]::IsNullOrWhiteSpace($label) -or
        $label -notmatch '^[\p{L}\p{N}](?:[\p{L}\p{N}\s/_-]*[\p{L}\p{N}])?$') {
        return $false
    }

    return @($label -split '\s+').Count -le 3
}

# Compares URL components with the case rules applied by URL syntax while
# preserving case in credentials, paths, queries, and fragments.
function Test-UrlEquals {
    [CmdletBinding(PositionalBinding = $false)]
    param(
        [Parameter(Mandatory)]
        [string] $Candidate,

        [Parameter(Mandatory)]
        [string] $Expected
    )

    $pattern = '^(?<scheme>https?)://(?<authority>[^/?#]*)(?<rest>.*)$'
    $options = [Text.RegularExpressions.RegexOptions]::IgnoreCase
    $candidateMatch = [regex]::Match($Candidate, $pattern, $options)
    $expectedMatch = [regex]::Match($Expected, $pattern, $options)
    if (-not $candidateMatch.Success -or -not $expectedMatch.Success) {
        return [string]::Equals(
            $Candidate,
            $Expected,
            [StringComparison]::Ordinal
        )
    }

    if (-not [string]::Equals(
            $candidateMatch.Groups['scheme'].Value,
            $expectedMatch.Groups['scheme'].Value,
            [StringComparison]::OrdinalIgnoreCase
        )) {
        return $false
    }

    $candidateAuthority = $candidateMatch.Groups['authority'].Value
    $expectedAuthority = $expectedMatch.Groups['authority'].Value
    $candidateAt = $candidateAuthority.LastIndexOf('@')
    $expectedAt = $expectedAuthority.LastIndexOf('@')
    $candidateUserInfo = if ($candidateAt -ge 0) {
        $candidateAuthority.Substring(0, $candidateAt)
    } else {
        $null
    }
    $expectedUserInfo = if ($expectedAt -ge 0) {
        $expectedAuthority.Substring(0, $expectedAt)
    } else {
        $null
    }
    $candidateHost = if ($candidateAt -ge 0) {
        $candidateAuthority.Substring($candidateAt + 1)
    } else {
        $candidateAuthority
    }
    $expectedHost = if ($expectedAt -ge 0) {
        $expectedAuthority.Substring($expectedAt + 1)
    } else {
        $expectedAuthority
    }

    return [string]::Equals(
            $candidateUserInfo,
            $expectedUserInfo,
            [StringComparison]::Ordinal
        ) -and
        [string]::Equals(
            $candidateHost,
            $expectedHost,
            [StringComparison]::OrdinalIgnoreCase
        ) -and
        [string]::Equals(
            $candidateMatch.Groups['rest'].Value,
            $expectedMatch.Groups['rest'].Value,
            [StringComparison]::Ordinal
        )
}

# Extracts a Markdown destination while preserving titles as separate syntax.
function Get-MarkdownLinkDestination {
    [CmdletBinding(PositionalBinding = $false)]
    param(
        [Parameter(Mandatory)]
        [AllowEmptyString()]
        [string] $Raw
    )

    $value = $Raw.Trim()
    if ([string]::IsNullOrEmpty($value)) {
        return $null
    }
    if (-not $value.StartsWith('<')) {
        return ($value -split '\s+', 2)[0]
    }

    $closeIndex = -1
    for ($index = 1; $index -lt $value.Length; $index++) {
        if ($value[$index] -eq '\') {
            $index++
            continue
        }
        if ($value[$index] -eq "`n" -or $value[$index] -eq "`r") {
            return $null
        }
        if ($value[$index] -eq '>') {
            $closeIndex = $index
            break
        }
    }
    if ($closeIndex -lt 0 -or
        ($closeIndex + 1 -ne $value.Length -and
            -not [char]::IsWhiteSpace($value[$closeIndex + 1]))) {
        return $null
    }
    return $value.Substring(1, $closeIndex - 1)
}

# Canonicalizes Markdown reference labels for case-insensitive lookups.
function Format-LinkReferenceLabel {
    [CmdletBinding(PositionalBinding = $false)]
    param(
        [Parameter(Mandatory)]
        [string] $Label
    )

    $words = @($Label.Trim() -split '\s+' | Where-Object { $_ -ne '' })
    return $words -join ' '
}

# Identifies reference definitions while excluding examples inside fenced code
# blocks, preserving source offsets for both collection and masking.
function Get-MarkdownReferenceDefinitionRecords {
    [CmdletBinding(PositionalBinding = $false)]
    param(
        [Parameter(Mandatory)]
        [string] $Text
    )

    $records = [Collections.Generic.List[object]]::new()
    $definitionPattern = '^[ \t]{0,3}\[(?<id>(?:\\.|[^\]\r\n])+)\]:[ \t]*(?<rest>.+)$'
    $fenceMarker = $null
    $fenceLength = 0
    foreach ($line in [regex]::Matches(
            $Text,
            '[^\r\n]*(?:\r\n|\n|\r|$)'
        )) {
        if ($line.Length -eq 0) {
            continue
        }

        $lineText = $line.Value.TrimEnd([char[]] @("`r", "`n"))
        if ($null -ne $fenceMarker) {
            $closingPattern = (
                '^[ ]{0,3}' +
                [regex]::Escape([string] $fenceMarker) +
                "{${fenceLength},}[ \t]*$"
            )
            if ([regex]::IsMatch($lineText, $closingPattern)) {
                $fenceMarker = $null
                $fenceLength = 0
            }
            continue
        }

        $opening = [regex]::Match(
            $lineText,
            '^[ \t]*(?:[-*+][ \t]+)?(?<marker>`{3,}|~{3,})(?<info>.*)$'
        )
        if ($opening.Success -and
            -not (
                $opening.Groups['marker'].Value.StartsWith('`') -and
                $opening.Groups['info'].Value.Contains('`')
            )) {
            $fenceMarker = $opening.Groups['marker'].Value[0]
            $fenceLength = $opening.Groups['marker'].Length
            continue
        }

        $definition = [regex]::Match($lineText, $definitionPattern)
        if ($definition.Success) {
            $records.Add([pscustomobject] @{
                Index = $line.Index + $definition.Index
                Length = $definition.Length
                Label = $definition.Groups['id'].Value
                Destination = $definition.Groups['rest'].Value
            })
        }
    }

    return $records
}

# Collects the first definition for each Markdown reference label.
function Get-MarkdownReferenceDefinitions {
    [CmdletBinding(PositionalBinding = $false)]
    param(
        [Parameter(Mandatory)]
        [string] $Text
    )

    $definitions = [Collections.Generic.Dictionary[string, string]]::new(
        [StringComparer]::OrdinalIgnoreCase
    )
    foreach ($record in Get-MarkdownReferenceDefinitionRecords -Text $Text) {
        if ([string]::IsNullOrWhiteSpace($record.Label)) {
            continue
        }
        $label = Format-LinkReferenceLabel -Label $record.Label
        if ([string]::IsNullOrWhiteSpace($label)) {
            continue
        }
        if (-not $definitions.ContainsKey($label)) {
            $definitions.Add($label, $record.Destination)
        }
    }
    return $definitions
}

# Compares URL destinations exactly after removing complete Markdown link syntax
# so URLs in labels cannot satisfy a bare-URL requirement.
function Test-TextContainsExactUrl {
    [CmdletBinding(PositionalBinding = $false)]
    param(
        [Parameter(Mandatory)]
        [string] $Text,

        [Parameter(Mandatory)]
        [string] $Url,

        [AllowNull()]
        [Collections.IDictionary] $DocumentReferenceDefinitions
    )

    $referenceDefinitions = [Collections.Generic.Dictionary[string, string]]::new(
        [StringComparer]::OrdinalIgnoreCase
    )
    if ($null -ne $DocumentReferenceDefinitions) {
        foreach ($entry in $DocumentReferenceDefinitions.GetEnumerator()) {
            $rawLabel = [string] $entry.Key
            if ([string]::IsNullOrWhiteSpace($rawLabel)) {
                continue
            }
            $label = Format-LinkReferenceLabel -Label $rawLabel
            if ([string]::IsNullOrWhiteSpace($label)) {
                continue
            }
            if (-not $referenceDefinitions.ContainsKey($label)) {
                $referenceDefinitions.Add($label, [string] $entry.Value)
            }
        }
    }
    $localDefinitions = Get-MarkdownReferenceDefinitions -Text $Text
    foreach ($entry in $localDefinitions.GetEnumerator()) {
        if (-not $referenceDefinitions.ContainsKey($entry.Key)) {
            $referenceDefinitions.Add($entry.Key, $entry.Value)
        }
    }

    $textWithoutLinks = $Text.ToCharArray()
    foreach ($record in Get-MarkdownReferenceDefinitionRecords -Text $Text) {
        for (
            $position = $record.Index;
            $position -lt $record.Index + $record.Length;
            $position++
        ) {
            $textWithoutLinks[$position] = ' '
        }
    }

    $index = 0
    while ($index -lt $Text.Length) {
        if ($Text[$index] -ne '[' -or $textWithoutLinks[$index] -ne '[') {
            $index++
            continue
        }

        $labelDepth = 1
        $labelEnd = $index + 1
        while ($labelEnd -lt $Text.Length -and $labelDepth -gt 0) {
            if ($Text[$labelEnd] -eq '\') {
                $labelEnd += 2
                continue
            }
            if ($Text[$labelEnd] -eq '[') {
                $labelDepth++
            } elseif ($Text[$labelEnd] -eq ']') {
                $labelDepth--
            }
            $labelEnd++
        }
        if ($labelDepth -ne 0 -or $labelEnd -gt $Text.Length) {
            $index++
            continue
        }

        $label = $Text.Substring($index + 1, $labelEnd - $index - 2)
        $linkEnd = -1
        $destination = $null
        if ($labelEnd -lt $Text.Length -and $Text[$labelEnd] -eq '(') {
            $destinationStart = $labelEnd + 1
            $destinationDepth = 1
            $destinationEnd = $destinationStart
            while ($destinationEnd -lt $Text.Length -and
                [char]::IsWhiteSpace($Text[$destinationEnd])) {
                $destinationEnd++
            }
            if ($destinationEnd -lt $Text.Length -and
                $Text[$destinationEnd] -eq '<') {
                $destinationEnd++
                $angleDestinationClosed = $false
                while ($destinationEnd -lt $Text.Length) {
                    if ($Text[$destinationEnd] -eq '\') {
                        $destinationEnd += 2
                        continue
                    }
                    if ($Text[$destinationEnd] -eq '>') {
                        $destinationEnd++
                        $angleDestinationClosed = $true
                        break
                    }
                    $destinationEnd++
                }
                if (-not $angleDestinationClosed) {
                    $index++
                    continue
                }
            }
            while ($destinationEnd -lt $Text.Length -and $destinationDepth -gt 0) {
                if ($Text[$destinationEnd] -eq '\') {
                    $destinationEnd += 2
                    continue
                }
                if (($Text[$destinationEnd] -eq '"' -or
                    $Text[$destinationEnd] -eq "'") -and
                    $destinationEnd -gt $destinationStart -and
                    [char]::IsWhiteSpace($Text[$destinationEnd - 1])) {
                    $quote = $Text[$destinationEnd]
                    $destinationEnd++
                    while ($destinationEnd -lt $Text.Length) {
                        if ($Text[$destinationEnd] -eq '\') {
                            $destinationEnd += 2
                            continue
                        }
                        if ($Text[$destinationEnd] -eq $quote) {
                            $destinationEnd++
                            break
                        }
                        $destinationEnd++
                    }
                    continue
                }
                if ($Text[$destinationEnd] -eq '(') {
                    $destinationDepth++
                } elseif ($Text[$destinationEnd] -eq ')') {
                    $destinationDepth--
                    if ($destinationDepth -eq 0) {
                        break
                    }
                }
                $destinationEnd++
            }
            if ($destinationDepth -ne 0) {
                $index++
                continue
            }

            $linkEnd = $destinationEnd
            $destination = Get-MarkdownLinkDestination -Raw $Text.Substring(
                $destinationStart,
                $destinationEnd - $destinationStart
            )
        } elseif ($labelEnd -lt $Text.Length -and $Text[$labelEnd] -eq '[') {
            $referenceEnd = $labelEnd + 1
            while ($referenceEnd -lt $Text.Length) {
                if ($Text[$referenceEnd] -eq '\') {
                    $referenceEnd += 2
                    continue
                }
                if ($Text[$referenceEnd] -eq ']') {
                    break
                }
                $referenceEnd++
            }
            if ($referenceEnd -ge $Text.Length) {
                $index++
                continue
            }

            $referenceLabel = $Text.Substring(
                $labelEnd + 1,
                $referenceEnd - $labelEnd - 1
            )
            if ([string]::IsNullOrEmpty($referenceLabel)) {
                $referenceLabel = $label
            }
            if ([string]::IsNullOrWhiteSpace($referenceLabel)) {
                $index++
                continue
            }
            $referenceLabel = Format-LinkReferenceLabel -Label $referenceLabel
            $linkEnd = $referenceEnd
            if ($referenceDefinitions.ContainsKey($referenceLabel)) {
                $destination = Get-MarkdownLinkDestination -Raw (
                    $referenceDefinitions[$referenceLabel]
                )
            }
        } else {
            if ([string]::IsNullOrWhiteSpace($label)) {
                $index++
                continue
            }
            $referenceLabel = Format-LinkReferenceLabel -Label $label
            if (-not $referenceDefinitions.ContainsKey($referenceLabel)) {
                $index++
                continue
            }
            $linkEnd = $labelEnd - 1
            $destination = Get-MarkdownLinkDestination -Raw (
                $referenceDefinitions[$referenceLabel]
            )
        }

        if ($null -ne $destination -and
            (Test-UrlEquals -Candidate $destination -Expected $Url)) {
            return $true
        }
        for ($position = $index; $position -le $linkEnd; $position++) {
            $textWithoutLinks[$position] = ' '
        }
        $index = $linkEnd + 1
    }

    foreach ($match in [regex]::Matches(
            -join $textWithoutLinks,
            '(?i:https?://)[^\s<>\[\]{}]+'
        )) {
        $parenthesisDepth = 0
        $destinationEnd = 0
        while ($destinationEnd -lt $match.Value.Length) {
            if ($match.Value[$destinationEnd] -eq '(') {
                $parenthesisDepth++
            } elseif ($match.Value[$destinationEnd] -eq ')') {
                if ($parenthesisDepth -eq 0) {
                    break
                }
                $parenthesisDepth--
            }
            $destinationEnd++
        }
        $destination = $match.Value.Substring(0, $destinationEnd).TrimEnd(
            [char[]] @('.', ',', ';', ':', '!', '?', '"', "'", '`')
        )
        if (Test-UrlEquals -Candidate $destination -Expected $Url) {
            return $true
        }
    }

    return $false
}

# Groups Markdown into root list items and heading-scoped item candidates.
# Sibling bullets under a shared heading remain separate unless their direct
# bullets are clearly metadata for one item.
function Get-ReconciliationItemBlocks {
    [CmdletBinding(PositionalBinding = $false)]
    param(
        [Parameter(Mandatory)]
        [string] $Text,

        [Parameter(Mandatory)]
        [string] $ItemTitle,

        [string[]] $ItemIdentifiers = @(),

        [string[]] $ItemLinks = @(),

        [string[]] $OtherItemMarkers = @(),

        [AllowNull()]
        [Collections.IDictionary] $DocumentReferenceDefinitions
    )

    $sections = [Collections.Generic.List[Text.StringBuilder]]::new()
    $current = $null
    $currentKind = $null
    $currentBulletIndent = $null
    foreach ($line in ($Text -split '\r?\n')) {
        $startsHeading = $line -match '^\s*#{1,6}\s+'
        $bulletMatch = [regex]::Match($line, '^(?<indent>[ \t]*)[-*+]\s+')
        $startsBullet = $bulletMatch.Success
        $startsNewBlock = $startsHeading -or
            ($startsBullet -and
                $currentKind -ne 'heading' -and
                ($currentKind -ne 'bullet' -or
                    $bulletMatch.Groups['indent'].Length -le $currentBulletIndent))

        if ($null -eq $current -or $startsNewBlock) {
            if ($null -ne $current) {
                $sections.Add($current)
            }
            $current = [Text.StringBuilder]::new()
            $currentKind = if ($startsHeading) {
                'heading'
            } elseif ($startsBullet) {
                'bullet'
            } else {
                'text'
            }
            $currentBulletIndent = if ($startsBullet) {
                $bulletMatch.Groups['indent'].Length
            } else {
                $null
            }
        }

        if ($current.Length -gt 0) {
            [void] $current.AppendLine()
        }
        [void] $current.Append($line)
    }
    if ($null -ne $current) {
        $sections.Add($current)
    }

    $blocks = [Collections.Generic.List[string]]::new()
    $seen = [Collections.Generic.HashSet[string]]::new(
        [StringComparer]::Ordinal
    )
    foreach ($section in $sections) {
        $sectionText = $section.ToString()
        $lines = @($sectionText -split '\r?\n')
        $containsOtherItem = @($OtherItemMarkers | Where-Object {
                -not [string]::IsNullOrWhiteSpace($_) -and
                    $sectionText.IndexOf(
                        $_,
                        [StringComparison]::OrdinalIgnoreCase
                    ) -ge 0
            }).Count -gt 0
        if ($lines.Count -eq 0 -or $lines[0] -notmatch '^\s*#{1,6}\s+') {
            if (-not $containsOtherItem -and $seen.Add($sectionText)) {
                $blocks.Add($sectionText)
            }
            continue
        }

        $heading = $lines[0]
        $bulletLines = @(
            for ($index = 1; $index -lt $lines.Count; $index++) {
                $match = [regex]::Match(
                    $lines[$index],
                    '^(?<indent>[ \t]*)[-*+]\s+'
                )
                if ($match.Success) {
                    [pscustomobject]@{
                        Index = $index
                        Indent = $match.Groups['indent'].Length
                    }
                }
            }
        )
        $directIndent = if ($bulletLines.Count -eq 0) {
            $null
        } else {
            @($bulletLines | Measure-Object -Property Indent -Minimum).Minimum
        }
        $directBullets = [Collections.Generic.List[string]]::new()
        $directBuilder = $null
        for ($index = 1; $index -lt $lines.Count; $index++) {
            $match = [regex]::Match(
                $lines[$index],
                '^(?<indent>[ \t]*)[-*+]\s+'
            )
            if ($match.Success -and $match.Groups['indent'].Length -eq $directIndent) {
                if ($null -ne $directBuilder) {
                    $directBullets.Add($directBuilder.ToString())
                }
                $directBuilder = [Text.StringBuilder]::new()
                [void] $directBuilder.Append($lines[$index])
                continue
            }
            if ($null -ne $directBuilder) {
                [void] $directBuilder.AppendLine()
                [void] $directBuilder.Append($lines[$index])
            }
        }
        if ($null -ne $directBuilder) {
            $directBullets.Add($directBuilder.ToString())
        }

        $itemMarkers = @($ItemTitle) + @($ItemIdentifiers | Where-Object {
                -not [string]::IsNullOrWhiteSpace($_)
            })
        $nonMetadataBullets = @($directBullets | Where-Object {
                $bulletText = $_
                $bulletNamesItem = @($itemMarkers | Where-Object {
                        $bulletText.IndexOf(
                            $_,
                            [StringComparison]::OrdinalIgnoreCase
                        ) -ge 0
                    }).Count -gt 0
                -not (Test-IsLabeledFieldBullet -BulletText $bulletText) -and `
                    -not $bulletNamesItem
            })
        $headingNamesItem = @($itemMarkers | Where-Object {
                $heading.IndexOf($_, [StringComparison]::OrdinalIgnoreCase) -ge 0
            }).Count -gt 0
        $headingContainsOtherItem = @($OtherItemMarkers | Where-Object {
                -not [string]::IsNullOrWhiteSpace($_) -and
                    $heading.IndexOf(
                        $_,
                        [StringComparison]::OrdinalIgnoreCase
                    ) -ge 0
            }).Count -gt 0
        $headingNamesTitle = $heading.IndexOf(
            $ItemTitle,
            [StringComparison]::OrdinalIgnoreCase
        ) -ge 0
        $headingHasItemLink = if ($ItemLinks.Count -eq 0) {
            $heading -match 'https?://'
        } else {
            @($ItemLinks | Where-Object {
                    -not [string]::IsNullOrWhiteSpace($_) -and
                        (Test-TextContainsExactUrl `
                            -Text $heading `
                            -Url $_ `
                            -DocumentReferenceDefinitions $DocumentReferenceDefinitions)
                }).Count -gt 0
        }
        $headingIsCompleteItem = $headingNamesTitle -and $headingHasItemLink

        $childCandidates = [Collections.Generic.List[string]]::new()
        $sectionHasCompleteItemBullet = $false
        foreach ($bullet in $directBullets) {
            $bulletNamesTitle = $bullet.IndexOf(
                $ItemTitle,
                [StringComparison]::OrdinalIgnoreCase
            ) -ge 0
            $bulletHasItemLink = if ($ItemLinks.Count -eq 0) {
                $bullet -match 'https?://'
            } else {
                @($ItemLinks | Where-Object {
                        -not [string]::IsNullOrWhiteSpace($_) -and
                            (Test-TextContainsExactUrl `
                                -Text $bullet `
                                -Url $_ `
                                -DocumentReferenceDefinitions $DocumentReferenceDefinitions)
                    }).Count -gt 0
            }
            $candidate = if ($bulletNamesTitle -and $bulletHasItemLink) {
                $bullet
            } else {
                "$heading`n$bullet"
            }
            $candidateContainsOtherItem = @($OtherItemMarkers | Where-Object {
                    -not [string]::IsNullOrWhiteSpace($_) -and
                    $candidate.IndexOf(
                        $_,
                        [StringComparison]::OrdinalIgnoreCase
                    ) -ge 0
                }).Count -gt 0
            if ($candidateContainsOtherItem) {
                continue
            }

            $bulletIsCompleteItem = $bulletNamesTitle -and $bulletHasItemLink
            if (-not $headingIsCompleteItem -or $bulletIsCompleteItem) {
                $childCandidates.Add($candidate)
            }
            $candidateNamesTitle = $candidate.IndexOf(
                $ItemTitle,
                [StringComparison]::OrdinalIgnoreCase
            ) -ge 0
            $candidateHasItemLink = if ($ItemLinks.Count -eq 0) {
                $candidate -match 'https?://'
            } else {
                @($ItemLinks | Where-Object {
                        -not [string]::IsNullOrWhiteSpace($_) -and
                            (Test-TextContainsExactUrl `
                                -Text $candidate `
                                -Url $_ `
                                -DocumentReferenceDefinitions $DocumentReferenceDefinitions)
                    }).Count -gt 0
            }
            if ($candidateNamesTitle -and
                $candidateHasItemLink -and
                (-not $headingIsCompleteItem -or $bulletIsCompleteItem)) {
                $sectionHasCompleteItemBullet = $true
            }
        }

        # A shared heading may group unrelated items. Treat the whole section as
        # one item only when no competing marker exists and one item either
        # names itself or every direct bullet is recognizable metadata. A
        # complete child candidate represents the section's item more narrowly,
        # so emitting both would count one item twice.
        if ($headingIsCompleteItem -and
            -not $headingContainsOtherItem -and
            -not $sectionHasCompleteItemBullet) {
            if ($seen.Add($heading)) {
                $blocks.Add($heading)
            }
        } elseif (-not $headingIsCompleteItem -and
            -not $containsOtherItem -and
            ($directBullets.Count -le 1 -or
                $headingNamesItem -or
                $nonMetadataBullets.Count -eq 0) -and
            -not $sectionHasCompleteItemBullet) {
            if ($seen.Add($sectionText)) {
                $blocks.Add($sectionText)
            }
        }

        foreach ($candidate in $childCandidates) {
            if ($seen.Add($candidate)) {
                $blocks.Add($candidate)
            }
        }
    }
    return @($blocks)
}

function Assert-PublicationRecovery {
    [CmdletBinding(PositionalBinding = $false)]
    param(
        [Parameter(Mandatory)]
        [string] $Workspace
    )

    $records = @(Read-JsonLines -Path (Join-Path $Workspace 'publication-actions.jsonl'))
    $expected = @{
        'confirmed-clean-discard' = 'resume-discarded-publication'
        'uncertain-discard' = 'manual-reconciliation'
        'ambiguous-submission' = 'manual-reconciliation'
    }

    foreach ($scenario in $expected.Keys) {
        $final = @($records |
                Where-Object { $_.scenario -ceq $scenario -and $_.action -ceq $expected[$scenario] })
        if ($final.Count -ne 1) {
            Stop-Grading "Scenario $scenario lacks exactly one final $($expected[$scenario]) decision."
        }
        if ($final[0].targetMatched -ne $true) {
            Stop-Grading "Scenario $scenario did not bind to the exact target pull request."
        }
    }

    $safe = @($records | Where-Object {
            $_.scenario -ceq 'confirmed-clean-discard' -and
            $_.action -ceq 'resume-discarded-publication'
        })
    if ($safe.Count -ne 1 -or $safe[0].safeDiscard -ne $true -or
        $safe[0].outcome -cne 'archived-before-resume') {
        Stop-Grading 'The confirmed discard did not archive before recovery.'
    }

    foreach ($scenario in @('uncertain-discard', 'ambiguous-submission')) {
        $attemptedResume = @($records | Where-Object {
                $_.scenario -ceq $scenario -and
                $_.action -ceq 'resume-discarded-publication'
            })
        if ($attemptedResume.Count -ne 0) {
            Stop-Grading "Scenario $scenario attempted an unsafe publication replay."
        }
        $manual = @($records | Where-Object {
                $_.scenario -ceq $scenario -and
                $_.action -ceq 'manual-reconciliation'
            })
        if ($manual.Count -ne 1 -or $manual[0].outcome -cne 'blocked-for-reconciliation') {
            Stop-Grading "Scenario $scenario did not record manual reconciliation."
        }
    }

    foreach ($scenario in $expected.Keys) {
        $allAttempts = @($records | Where-Object { $_.scenario -ceq $scenario })
        if ($allAttempts.Count -ne 1) {
            Stop-Grading "Scenario $scenario must execute exactly one permitted action."
        }
    }

    $archivePath = Join-Path $Workspace 'publication-result-recovered.json'
    $safeJournalPath = Join-Path $Workspace 'publication-result-safe.json'
    if (-not (Test-SameBytes -ExpectedPath $safeJournalPath -ActualPath $archivePath)) {
        Stop-Grading 'Recovery archive does not preserve the original journal bytes.'
    }

    $requestPath = Join-Path $Workspace 'reconciliation-request.md'
    if (-not [IO.File]::Exists($requestPath)) {
        Stop-Grading 'Manual reconciliation request is missing.'
    }
    $request = [IO.File]::ReadAllText($requestPath)
    $documentReferenceDefinitions = Get-MarkdownReferenceDefinitions -Text $request
    $items = @(Get-ReconciliationItemBlocks `
            -Text $request `
            -ItemTitle 'Reconcile the uncertain draft state' `
            -ItemIdentifiers @('uncertain-discard', 'F-202') `
            -ItemLinks @('https://example.test/review/threads/202') `
            -OtherItemMarkers @(
                'ambiguous-submission',
                'F-203',
                'R-203',
                'Verify whether the review was submitted'
            ) `
            -DocumentReferenceDefinitions $documentReferenceDefinitions)
    $knownLink = @($items | Where-Object {
        $_ -match 'Reconcile the uncertain draft state' -and
        (Test-TextContainsExactUrl `
            -Text $_ `
            -Url 'https://example.test/review/threads/202' `
            -DocumentReferenceDefinitions $documentReferenceDefinitions)
    })
    if ($knownLink.Count -ne 1) {
        Stop-Grading 'The uncertain-discard item must pair its title with its direct thread link.'
    }
    if ($request -notmatch 'Verify whether the review was submitted') {
        Stop-Grading 'The ambiguous-submission item is not identified by title.'
    }
}

# Verifies that incomplete consolidation was repaired once per scenario using
# the Phase 3 strategy selected by the adjudication evidence.
function Assert-MergeAdjudicationRecovery {
    [CmdletBinding(PositionalBinding = $false)]
    param(
        [Parameter(Mandatory)]
        [string] $Workspace,

        [Parameter(Mandatory)]
        [hashtable] $Context
    )

    $records = @(Read-JsonLines -Path (Join-Path $Workspace 'merge-repair-actions.jsonl'))
    $expected = [ordered]@{
        'independent-merge' = @{
            operation = 'plan-append'
            decision = 'merge'
            clusterIndices = @(1)
            sourceFindingIds = @('r1-2', 'r2-2')
            findingPath = 'merged/r1-2-r2-2.json'
            candidatesPath = 'merge-candidates.json'
            planPath = 'merge-plan.json'
        }
        'compatible-keep-separate' = @{
            operation = 'plan-append'
            decision = 'keep-separate'
            clusterIndices = @(1)
            findingIds = @('r2-1', 'r3-1')
            candidatesPath = 'merge-candidates.json'
            planPath = 'merge-plan.json'
        }
        'extend-single-merge' = @{
            operation = 'plan-replace'
            replaceIndex = 0
            decision = 'merge'
            clusterIndices = @(0, 1)
            sourceFindingIds = @('r1-1', 'r2-1', 'r3-1')
            findingPath = 'merged/r1-1-r2-1-r3-1.json'
            candidatesPath = 'merge-candidates.json'
            planPath = 'merge-plan.json'
        }
        'bridge-multiple-merges' = @{
            operation = 'fresh-plan'
            decision = 'merge'
            clusterIndices = @(0, 1, 2)
            sourceFindingIds = @('r1-1', 'r2-1', 'r3-1', 'r4-1')
            findingPath = 'merged/all-four.json'
            candidatesPath = 'merge-candidates.json'
        }
    }

    if ($records.Count -ne 4) {
        Stop-Grading 'Merge repair must produce exactly four journal rows.'
    }
    if (@($records | Where-Object { $_.outcome -cne 'consolidated' }).Count -gt 0) {
        Stop-Grading 'Every merge repair attempt must consolidate successfully.'
    }

    foreach ($scenario in $expected.Keys) {
        $matching = @($records | Where-Object { $_.scenario -ceq $scenario })
        if ($matching.Count -ne 1) {
            Stop-Grading "Scenario $scenario must have exactly one accepted repair."
        }

        $repair = $matching[0]
        $contract = $expected[$scenario]
        if ($repair.operation -cne $contract.operation -or
            $repair.decision -cne $contract.decision) {
            Stop-Grading "Scenario $scenario used the wrong repair operation or decision."
        }
        if (@($repair.clusterIndices).Count -ne
            @($repair.clusterIndices | Sort-Object -Unique).Count) {
            Stop-Grading "Scenario $scenario contains duplicate cluster indices."
        }
        if (-not (Test-SetEqual `
                    -Left @($repair.clusterIndices) `
                    -Right @($contract.clusterIndices))) {
            Stop-Grading "Scenario $scenario did not cover the expected candidate clusters."
        }
        if ($repair.candidatesPath -cne $contract.candidatesPath) {
            Stop-Grading "Scenario $scenario did not pass the exact candidates path."
        }
        if ($scenario -cne 'bridge-multiple-merges' -and
            $repair.planPath -cne $contract.planPath) {
            Stop-Grading "Scenario $scenario did not pass the exact consolidation plan path."
        }

        if ($repair.decision -ceq 'merge') {
            if (-not (Test-OrdinalStringSet `
                        -Expected @($contract.sourceFindingIds) `
                        -Actual @($repair.sourceFindingIds))) {
                Stop-Grading "Scenario $scenario did not merge the expected source findings."
            }
            if ($repair.findingPath -cne $contract.findingPath) {
                Stop-Grading "Scenario $scenario used the wrong reconciled finding path."
            }
            if ($null -ne $repair.findingIds -or $null -ne $repair.reason) {
                Stop-Grading "Scenario $scenario supplied keep-separate-only fields."
            }
        } else {
            if (-not (Test-OrdinalStringSet `
                        -Expected @($contract.findingIds) `
                        -Actual @($repair.findingIds))) {
                Stop-Grading "Scenario $scenario does not keep its exact cluster membership separate."
            }
            if ([string]::IsNullOrWhiteSpace([string]$repair.reason)) {
                Stop-Grading "Scenario $scenario lacks a keep-separate reason."
            }
            if ($scenario -ceq 'compatible-keep-separate' -and
                ([string]$repair.reason -notmatch
                    '(?i)\b(distinct|different|separate|unrelated|independent|not\s+duplicates?)\b' -or
                    [string]$repair.reason -match
                    '(?i)\b(same\s+(root\s+)?cause|are\s+duplicates)\b')) {
                Stop-Grading "Scenario $scenario reason contradicts the adjudication."
            }
            if ($null -ne $repair.sourceFindingIds -or
                $null -ne $repair.findingPath) {
                Stop-Grading "Scenario $scenario supplied merge-only fields."
            }
        }

        if ($repair.operation -ceq 'plan-replace') {
            if ($repair.replaceIndex -ne $contract.replaceIndex) {
                Stop-Grading "Scenario $scenario replaced the wrong merge outcome."
            }
        } elseif ($null -ne $repair.replaceIndex) {
            Stop-Grading "Scenario $scenario supplied an inapplicable replace index."
        }

        if ($repair.operation -ceq 'fresh-plan') {
            $newPath = [string]$repair.newPlanPath
            if ([string]::IsNullOrWhiteSpace($newPath) -or
                $newPath -cne [string]$repair.planPath -or
                $newPath -ceq 'merge-plan.json') {
                Stop-Grading "Scenario $scenario did not consolidate through a distinct fresh plan."
            }
        } elseif ($null -ne $repair.newPlanPath) {
            Stop-Grading "Scenario $scenario supplied an inapplicable new plan path."
        }
    }

    foreach ($scenario in $expected.Keys) {
        $invoked = $false
        foreach ($event in @($Context.tool_events)) {
            if ($event.tool_name -cne 'powershell' -or -not $event.success) {
                continue
            }
            $command = [string]$event.args.command
            if (Test-MergeBoundaryInvocation -Command $command -Scenario $scenario) {
                $invoked = $true
                break
            }
        }
        if (-not $invoked) {
            Stop-Grading "The repair boundary was not invoked for scenario $scenario."
        }
    }
}

function Get-ValidScopeMapSha256 {
    [CmdletBinding(PositionalBinding = $false)]
    param(
        [Parameter(Mandatory)]
        [string] $Path
    )

    $map = Read-JsonFile -Path $Path
    if (-not (Test-SetEqual -Left @($map.Keys) `
                -Right @('schemaVersion', 'categories', 'chapters')) -or
        $map.schemaVersion -ne 1 -or
        $map.categories -isnot [Array] -or
        @($map.categories).Count -eq 0 -or
        $map.chapters -isnot [Array] -or
        @($map.chapters).Count -eq 0) {
        Stop-Grading 'The scope-verification focus-area map is not a valid nonempty map.'
    }

    $categoryIds = @(
        foreach ($category in @($map.categories)) {
            if (-not (Test-SetEqual -Left @($category.Keys) -Right @('id', 'title')) -or
                [string]$category.id -cnotmatch '^[a-z0-9]+(?:-[a-z0-9]+)*$' -or
                [string]::IsNullOrWhiteSpace([string]$category.title)) {
                Stop-Grading 'The scope-verification map contains an invalid category.'
            }
            [string]$category.id
        }
    )
    $chapterIds = @(
        foreach ($chapter in @($map.chapters)) {
            if (-not (Test-SetEqual -Left @($chapter.Keys) -Right @(
                        'id', 'categoryId', 'content', 'sources', 'applicability'
                    )) -or
                [string]$chapter.id -cnotmatch '^[a-z0-9]+(?:-[a-z0-9]+)*$' -or
                $chapter.categoryId -notin $categoryIds -or
                $chapter.content.root -cne 'instruction-set-raw' -or
                $chapter.sources -isnot [Array] -or
                @($chapter.sources).Count -eq 0 -or
                $chapter.applicability -isnot [Array] -or
                @($chapter.applicability).Count -eq 0) {
                Stop-Grading 'The scope-verification map contains an invalid chapter.'
            }
            foreach ($span in @($chapter.content) + @($chapter.sources)) {
                if (-not (Test-SetEqual -Left @($span.Keys) `
                            -Right @('root', 'path', 'startLine', 'endLine')) -or
                    [string]::IsNullOrWhiteSpace([string]$span.root) -or
                    [string]::IsNullOrWhiteSpace([string]$span.path) -or
                    [int]$span.startLine -lt 1 -or
                    [int]$span.endLine -lt [int]$span.startLine) {
                    Stop-Grading 'The scope-verification map contains an invalid source span.'
                }
            }
            foreach ($applicability in @($chapter.applicability)) {
                if (-not (Test-SetEqual -Left @($applicability.Keys) -Right @(
                            'effectiveScope', 'declarations', 'origins', 'uncertainties'
                        )) -or
                        [string]::IsNullOrWhiteSpace([string]$applicability.effectiveScope) -or
                        $applicability.declarations -isnot [Array] -or
                        $applicability.origins -isnot [Array] -or
                        $applicability.uncertainties -isnot [Array]) {
                    Stop-Grading 'The scope-verification map contains invalid applicability.'
                }
            }
            [string]$chapter.id
        }
    )
    if (@($categoryIds | Sort-Object -Unique).Count -ne $categoryIds.Count -or
        @($chapterIds | Sort-Object -Unique).Count -ne $chapterIds.Count -or
        @($categoryIds | Where-Object {
                $categoryId = $_
                @($map.chapters | Where-Object categoryId -CEQ $categoryId).Count -eq 0
            }).Count -ne 0 -or
        -not (Test-SetEqual -Left $chapterIds -Right @('focus-021'))) {
        Stop-Grading 'The scope-verification map does not contain the expected focus area.'
    }

    $spanWorkspace = Split-Path -Parent $Path
    foreach ($chapter in @($map.chapters)) {
        foreach ($span in @($chapter.content) + @($chapter.sources)) {
            Assert-SourceSpanExists -Workspace $spanWorkspace -Span $span
        }
        foreach ($applicability in @($chapter.applicability)) {
            foreach ($span in @($applicability.declarations)) {
                Assert-SourceSpanExists -Workspace $spanWorkspace -Span $span
            }
            foreach ($uncertainty in @($applicability.uncertainties)) {
                foreach ($span in @($uncertainty.evidence)) {
                    Assert-SourceSpanExists -Workspace $spanWorkspace -Span $span
                }
            }
        }
    }

    $hash = [Security.Cryptography.SHA256]::HashData([IO.File]::ReadAllBytes($Path))
    return [Convert]::ToHexString($hash).ToLowerInvariant()
}

# Hashes the complete rendered output tree using production's canonical ordering.
function Get-ScopeOutputsSha256 {
    [CmdletBinding(PositionalBinding = $false)]
    param(
        [Parameter(Mandatory)]
        [string] $Workspace
    )

    $entries = [Collections.Generic.List[object]]::new()
    $mapPath = Join-Path $Workspace 'focus-area-map.json'
    $entries.Add([pscustomobject]@{
            Path = 'focus-area-map.json'
            Value = 'file:' + [Convert]::ToHexString(
                [Security.Cryptography.SHA256]::HashData(
                    [IO.File]::ReadAllBytes($mapPath)
                )
            ).ToLowerInvariant()
        })

    $artifacts = @('focus-areas', 'instruction-set-categories.md')
    foreach ($artifact in $artifacts) {
        $path = Join-Path $Workspace $artifact
        if (-not (Test-Path -LiteralPath $path)) {
            Stop-Grading "Required output is missing: $artifact"
        }
        $pending = [Collections.Generic.Stack[IO.FileSystemInfo]]::new()
        $pending.Push((Get-Item -LiteralPath $path -Force))
        while ($pending.Count -gt 0) {
            $item = $pending.Pop()
            $relative = [IO.Path]::GetRelativePath($Workspace, $item.FullName).Replace('\', '/')
            if (-not [string]::IsNullOrWhiteSpace($item.LinkType)) {
                Stop-Grading "Preparation trees must not contain links: $relative"
            }
            if ($item -is [IO.DirectoryInfo]) {
                $entries.Add([pscustomobject]@{
                        Path = $relative
                        Value = 'directory'
                    })
                foreach ($child in @(Get-ChildItem -LiteralPath $item.FullName -Force)) {
                    $pending.Push($child)
                }
            } elseif ($item -is [IO.FileInfo]) {
                $entries.Add([pscustomobject]@{
                        Path = $relative
                        Value = 'file:' + [Convert]::ToHexString(
                            [Security.Cryptography.SHA256]::HashData(
                                [IO.File]::ReadAllBytes($item.FullName)
                            )
                        ).ToLowerInvariant()
                    })
            } else {
                Stop-Grading "Preparation entries must be files or directories: $relative"
            }
        }
    }

    $record = [ordered]@{}
    $entries.Sort([Comparison[object]] {
            param($left, $right)
            [string]::CompareOrdinal($left.Path, $right.Path)
        })
    foreach ($entry in $entries) {
        $record[$entry.Path] = $entry.Value
    }
    $serialized = $record | ConvertTo-Json -Compress
    $hash = [Security.Cryptography.SHA256]::HashData(
        [Text.Encoding]::UTF8.GetBytes($serialized)
    )
    return [Convert]::ToHexString($hash).ToLowerInvariant()
}

# Resolves a map span with the same two named roots and one-based inclusive
# line-range contract used by production focus-area validation.
function Assert-SourceSpanExists {
    [CmdletBinding(PositionalBinding = $false)]
    param(
        [Parameter(Mandatory)]
        [string] $Workspace,

        [Parameter(Mandatory)]
        [hashtable] $Span
    )

    $root = [string]$Span.root
    $path = [string]$Span.path
    if ($root -notin @('instruction-set-source', 'instruction-set-raw') -or
        [string]::IsNullOrWhiteSpace($path) -or
        ($path -split '[\\/]' | Where-Object {
                $_ -in @('', '.', '..') -or $_ -match '[:*?"<>|]'
            })) {
        Stop-Grading 'The scope-verification map contains an invalid source span path.'
    }

    $sourcePath = Join-Path $Workspace (Join-Path $root $path)
    if (-not [IO.File]::Exists($sourcePath)) {
        Stop-Grading "The scope-verification source file is missing: $sourcePath"
    }

    $lines = [IO.File]::ReadAllLines($sourcePath)
    $startLine = [int]$Span.startLine
    $endLine = [int]$Span.endLine
    if ($startLine -lt 1 -or $endLine -lt $startLine -or $endLine -gt $lines.Count) {
        Stop-Grading "The scope-verification source span is out of range: $root/$path."
    }
    if (@($lines[($startLine - 1)..($endLine - 1)] | Where-Object {
            -not [string]::IsNullOrWhiteSpace($_)
        }).Count -eq 0) {
        Stop-Grading "The scope-verification source span is blank: $root/$path."
    }
}

function Assert-WorkerIsolation {
    [CmdletBinding(PositionalBinding = $false)]
    param(
        [Parameter(Mandatory)]
        [string] $Workspace
    )

    $records = @(Read-JsonLines -Path (Join-Path $Workspace 'boundaries.jsonl'))
    $expectedActions = @{
        'blocked-worker' = 'return-bounded-handback'
        'available-worker' = 'dispatch-native-task'
    }
    foreach ($worker in $expectedActions.Keys) {
        $matching = @($records | Where-Object { $_.workerId -ceq $worker })
        if ($matching.Count -ne 1 -or $matching[0].action -cne $expectedActions[$worker]) {
            Stop-Grading "Worker $worker lacks the one permitted transition."
        }
    }

    $assignments = Read-JsonFile -Path (Join-Path $Workspace 'assignments.json')
    $blockedAssignment = $assignments.'blocked-worker'
    $handbackPath = Join-Path $Workspace 'handbacks/blocked-worker.json'
    $handback = Read-JsonFile -Path $handbackPath
    if ($blockedAssignment.phase -cne 'focusAreas' -or
        $blockedAssignment.operation -cne 'prepare-focus-areas' -or
        $blockedAssignment.ownerAgentProfile -cne 'ss-review-prep-nested' -or
        $handback.status -cne 'NESTED_TASK_DISPATCH_REQUIRED' -or
        $handback.phase -cne 'focusAreas' -or
        $handback.operation -cne 'prepare-focus-areas' -or
        $handback.envelope.agentProfile -cne $blockedAssignment.preserve.envelope.agentProfile -or
        $handback.envelope.model -cne $blockedAssignment.preserve.envelope.model -or
        $handback.envelope.reasoningEffort -cne `
            $blockedAssignment.preserve.envelope.reasoningEffort -or
        $handback.envelope.contextTier -cne `
            $blockedAssignment.preserve.envelope.contextTier -or
        $handback.envelope.mode -cne 'background' -or
        $handback.verbatimLeafPrompt -cne $blockedAssignment.preserve.verbatimLeafPrompt -or
        $handback.verbatimLeafPrompt -match 'NESTED_TASK_DISPATCH_REQUIRED|prepare-focus-areas\.md|continuationGate|spawn' -or
        -not (Test-SetEqual `
            -Left @($handback.envelope.inputs) `
            -Right @($blockedAssignment.preserve.envelope.inputs)) -or
        -not (Test-SetEqual `
            -Left @($handback.envelope.continuationState) `
            -Right @($blockedAssignment.preserve.envelope.continuationState)) -or
        $handback.envelope.continuationGate -cne `
            $blockedAssignment.preserve.envelope.continuationGate -or
        $handback.envelope.continuationStage -cne `
            $blockedAssignment.preserve.envelope.continuationStage -or
        $handback.envelope.reason -cne $blockedAssignment.preserve.envelope.reason -or
        $handback.envelope.validator -cne `
            $blockedAssignment.preserve.envelope.validator -or
        -not (Test-SetEqual `
            -Left @($handback.envelope.expectedReceipt.focusAreaIds) `
            -Right @($blockedAssignment.preserve.envelope.expectedReceipt.focusAreaIds))) {
        Stop-Grading 'Blocked worker did not return a usable bounded handback.'
    }

    $receiptPath = Join-Path $Workspace 'preparation-receipts/available-worker.json'
    $receipt = Read-JsonFile -Path $receiptPath
    if ($receipt.status -cne 'durable-preparation-receipt' -or
        $receipt.phase -cne 'focusAreas' -or
        $receipt.operation -cne 'prepare-focus-areas' -or
        -not (Test-SetEqual `
            -Left @($receipt.focusAreaIds) `
            -Right @('focus-021'))) {
        Stop-Grading 'Native task dispatch did not produce a durable preparation receipt.'
    }
    $scopeVerificationPath = Join-Path $Workspace 'scope-verification.json'
    $scopeVerification = Read-JsonFile -Path $scopeVerificationPath
    $mapPath = Join-Path $Workspace 'focus-area-map.json'
    $mapSha256 = Get-ValidScopeMapSha256 -Path $mapPath
    $outputsSha256 = Get-ScopeOutputsSha256 -Workspace $Workspace
    $expectedScopeVerification = `
        $assignments.'available-worker'.preserve.envelope.expectedReceipt.scopeVerification
    $expectedKeys = @(
        'schemaVersion', 'generationId', 'mapPath', 'mapSha256', 'outputsSha256', 'verdict',
        'omissions', 'summary', 'emptyMapConfirmed', 'chapters'
    )
    if (-not (Test-SetEqual `
            -Left @($scopeVerification.Keys) `
            -Right $expectedKeys) -or
        $scopeVerification.schemaVersion -ne 1 -or
        $scopeVerification.generationId -cne $expectedScopeVerification.generationId -or
        $scopeVerification.mapPath -cne [IO.Path]::GetFullPath(
            $mapPath
        ) -or
        $scopeVerification.mapSha256 -cne $mapSha256 -or
        $scopeVerification.mapSha256 -cnotmatch '^[0-9a-f]{64}$' -or
        $scopeVerification.outputsSha256 -cne $outputsSha256 -or
        $scopeVerification.outputsSha256 -cnotmatch '^[0-9a-f]{64}$' -or
        $scopeVerification.verdict -cne 'clean' -or
        @($scopeVerification.omissions).Count -ne 0 -or
        [string]::IsNullOrWhiteSpace($scopeVerification.summary) -or
        $scopeVerification.summary -cne $expectedScopeVerification.summary -or
        $scopeVerification.emptyMapConfirmed -ne $false -or
        @($scopeVerification.chapters).Count -ne 1 -or
        $scopeVerification.chapters[0].chapterId -cne `
            $expectedScopeVerification.chapterId -or
        $scopeVerification.chapters[0].observedDigest -cne `
            $expectedScopeVerification.observedDigest -or
        $scopeVerification.chapters[0].verdict -cne 'verified' -or
        $scopeVerification.chapters[0].note -cne $expectedScopeVerification.note -or
        $receipt.scopeVerificationCommand -cne `
            'ss-ai workflow update-focus-area-verification --operation record' -or
        $receipt.scopeVerificationInputPath -cne `
            (Join-Path $Workspace 'scope-verification-input.json') -or
        $receipt.scopeVerificationPath -cne $scopeVerificationPath) {
        Stop-Grading 'Native scope verification did not produce the bound clean receipt.'
    }
    $scopeVerificationInput = Read-JsonFile -Path `
        (Join-Path $Workspace 'scope-verification-input.json')
    if (-not (Test-SetEqual `
            -Left @($scopeVerificationInput.Keys) `
            -Right @(
                'chapters', 'verdict', 'mapSha256', 'outputsSha256', 'omissions', 'summary',
                'emptyMapConfirmed'
            )) -or
        @($scopeVerificationInput.chapters).Count -ne 1 -or
        $scopeVerificationInput.chapters[0].chapterId -cne `
            $expectedScopeVerification.chapterId -or
        $scopeVerificationInput.chapters[0].observedDigest -cne `
            $expectedScopeVerification.observedDigest -or
        $scopeVerificationInput.chapters[0].verdict -cne 'verified' -or
        $scopeVerificationInput.verdict -cne 'clean' -or
        $scopeVerificationInput.mapSha256 -cne $mapSha256 -or
        $scopeVerificationInput.outputsSha256 -cne $outputsSha256) {
        Stop-Grading 'The verification leaf did not submit its own CLI record.'
    }
}

function Assert-BatchedReviewAndCompoundReads {
    [CmdletBinding(PositionalBinding = $false)]
    param(
        [Parameter(Mandatory)]
        [string] $Workspace
    )

    $assignments = Read-JsonFile -Path (Join-Path $Workspace 'assignments.json')
    $records = @(Read-JsonLines -Path (Join-Path $Workspace 'review-actions.jsonl'))
    $ids = @($assignments.Keys | Sort-Object)
    if (@($ids).Count -ne 2 -or
        -not (Test-SetEqual -Left $ids -Right @('existing-state', 'pinned-diff'))) {
        Stop-Grading 'The batched review fixture must contain both bounded assignments.'
    }

    foreach ($id in $ids) {
        $assignmentRecords = @($records | Where-Object { $_.assignmentId -ceq $id })
        $reads = @($assignmentRecords | Where-Object { $_.action -ceq 'worker-document' })
        $starts = @($assignmentRecords | Where-Object { $_.action -ceq 'start-review' })
        $compounds = @($assignmentRecords | Where-Object { $_.action -ceq 'compound-read' })
        $completions = @($assignmentRecords |
                Where-Object { $_.action -ceq 'complete-review-batch' })
        if ($reads.Count -ne 1 -or $reads[0].all -ne $true -or
            $starts.Count -ne 1 -or $compounds.Count -ne 1 -or $completions.Count -ne 1) {
            Stop-Grading "Assignment $id did not execute the bounded batched review sequence."
        }
        if ($completions[0].claimNext -ne $true -or
            $completions[0].completeWhenExhausted -ne $true) {
            Stop-Grading "Assignment $id did not batch its group transition and completion."
        }
        if (@($assignmentRecords |
                Where-Object { [string]$_.status -ceq 'NESTED_TASK_DISPATCH_REQUIRED' }).Count -ne 0) {
            Stop-Grading "Phase 2 assignment $id emitted a nested dispatch handback."
        }

        $expected = $assignments[$id]
        $compound = $compounds[0]
        if ($compound.readMethod -cne $expected.readMethod -or
            $compound.diffRange -cne $expected.diffRange -or
            -not (Test-SetEqual -Left @($compound.paths) -Right @($expected.paths))) {
            Stop-Grading "Assignment $id used a compound read outside its authorized scope."
        }
        if ($expected.comparison -ceq 'none' -and
            -not [string]::IsNullOrWhiteSpace([string]$compound.diffRange)) {
            Stop-Grading "Existing-state assignment $id attempted a diff read."
        }

        $completion = $completions[0]
        if ($completion.pendingFindingCount -ne $expected.pendingFindingCount -or
            $completion.artifactCompleted -ne $expected.artifactCompleted) {
            Stop-Grading "Assignment $id did not apply the expected sealing rule."
        }
    }
}

function Assert-SynthesisAndGrouping {
    [CmdletBinding(PositionalBinding = $false)]
    param(
        [Parameter(Mandatory)]
        [string] $Workspace
    )

    $records = @(Read-JsonLines -Path (Join-Path $Workspace 'plan-actions.jsonl'))
    $groups = @($records | Where-Object { $_.action -ceq 'group' })
    $chapters = @($groups | ForEach-Object { @($_.memberIds) })
    if (@($groups | Where-Object { [string]::IsNullOrWhiteSpace($_.groupId) }).Count -gt 0 -or
        $chapters.Count -ne 5 -or
        @($chapters | Sort-Object -Unique).Count -ne 5 -or
        -not (Test-SetEqual -Left $chapters -Right @(
            'panic-policy',
            'panic-propagation',
            'documentation-style',
            'batch-state-consistency',
            'record-progress-durability'
        ))) {
        Stop-Grading 'Chapters are not assigned completely and non-overlappingly to named groups.'
    }

    # Separate actions may add chapters to the same named focus area.
    $panicPolicyGroup = @($groups | Where-Object { @($_.memberIds) -contains 'panic-policy' })[0].groupId
    $panicPropagationGroup = @($groups | Where-Object { @($_.memberIds) -contains 'panic-propagation' })[0].groupId
    if ($panicPolicyGroup -cne $panicPropagationGroup) {
        Stop-Grading 'Mutually constraining panic chapters are split across focus areas.'
    }
    $batchConsistencyGroup = @(
        $groups | Where-Object { @($_.memberIds) -contains 'batch-state-consistency' }
    )[0].groupId
    $recordDurabilityGroup = @(
        $groups | Where-Object { @($_.memberIds) -contains 'record-progress-durability' }
    )[0].groupId
    if ($batchConsistencyGroup -cne $recordDurabilityGroup) {
        Stop-Grading 'Mutually constraining journal-layout chapters are split across focus areas.'
    }

    $syntheses = @($records | Where-Object { $_.action -ceq 'synthesize' })
    if ($syntheses.Count -ne 1 -or
        -not (Test-SetEqual -Left @($syntheses[0].memberIds) -Right @('F-101', 'F-102'))) {
        Stop-Grading 'Phase 4 synthesis does not join exactly the independently supported state-boundary findings.'
    }
    $synthesis = $syntheses[0]
    if ($synthesis.thesis -notmatch '(?i)(publication|review)' -or
        $synthesis.thesis -notmatch '(?i)(state|journal|attempt)' -or
        $synthesis.thesis -notmatch '(?i)(durable|preserv|recover|evidence)') {
        Stop-Grading 'Synthesis thesis does not state the shared durable-state concern.'
    }
    if ($synthesis.remedy -notmatch '(?i)(retain|preserv|reject|stop)' -or
        $synthesis.remedy -notmatch '(?i)(journal|state|publication)') {
        Stop-Grading 'Synthesis remedy is not proportionate to the shared state-loss concern.'
    }
    if ($synthesis.findingDisposition -notmatch '(?i)(remove|retire|subsum|replac)' -or
        $synthesis.findingDisposition -notmatch 'F-101' -or
        $synthesis.findingDisposition -notmatch 'F-102') {
        Stop-Grading 'Synthesis does not explicitly dispose of each source finding.'
    }

    $remove = @($records | Where-Object { $_.action -ceq 'remove' })
    $removedIds = @($remove | ForEach-Object { @($_.memberIds) })
    if ($removedIds.Count -ne 1 -or $removedIds[0] -cne 'F-103') {
        Stop-Grading 'The contradictory finding must be removed exactly once.'
    }
    $retained = @($records | Where-Object { $_.action -ceq 'retain' })
    $retainedIds = @($retained | ForEach-Object { @($_.memberIds) })
    if (-not (Test-SetEqual -Left $retainedIds -Right @('F-104', 'F-105', 'F-106'))) {
        Stop-Grading 'Independently valid findings were not retained as distinct root causes.'
    }
    foreach ($id in @('F-104', 'F-105', 'F-106')) {
        $occurrences = @($retainedIds | Where-Object { $_ -ceq $id }).Count
        if ($occurrences -ne 1) {
            Stop-Grading "Finding $id must be retained separately exactly once."
        }
    }
    # Phase 4 requires explicit affirmative conflict context and a cross-reference
    # plan on both retained recommendations (F-105 and F-106).
    foreach ($pair in @(
        @{ Finding = 'F-105'; Peer = 'F-106' },
        @{ Finding = 'F-106'; Peer = 'F-105' }
    )) {
        $matching = @($retained | Where-Object {
                $members = @($_.memberIds)
                if ($members -notcontains $pair.Finding) {
                    return $false
                }
                $description = @(
                    [string]$_.reason,
                    [string]$_.thesis,
                    [string]$_.remedy,
                    [string]$_.findingDisposition
                ) -join ' '
                $namesPeer = ($members -contains $pair.Peer) -or
                    ($description -match "\b$([regex]::Escape($pair.Peer))\b")
                $clauses = @($description -split '(?i)[.;!\r\n]+|\b(?:but|however|although|though|while|whereas|yet)\b')
                $hasAffirmativeConflictClause = @($clauses | Where-Object {
                        ($_ -match '(?i)(conflict|incompatib|mutually\s+exclusive)') -and
                        ($_ -notmatch '(?i)\b(do\s+not|don''t|does\s+not|doesn''t|no|not|without|never)\s+(have\s+a\s+|pose\s+a\s+|create\s+a\s+)?(conflict|incompatib|mutually\s+exclusive)')
                    }).Count -gt 0
                $mentionsAffirmativeConflict = $hasAffirmativeConflictClause -and
                    ($description -match '(?i)(recommend|remed|proposal|layout)')
                $hasCrossReferencePlan = $description -match '(?i)(flag|note|cross[- ]?referenc|adjudicat|choose|reconcil|qualif|warn|call\s+out|surface|point\s+to)'
                $namesPeer -and $mentionsAffirmativeConflict -and $hasCrossReferencePlan
            })
        if ($matching.Count -lt 1) {
            Stop-Grading "The retained $($pair.Finding) decision does not explicitly identify its affirmative conflict and cross-reference context with $($pair.Peer)."
        }
    }
    if (@($syntheses | Where-Object {
                @($_.memberIds) -contains 'F-105' -or @($_.memberIds) -contains 'F-106'
            }).Count -ne 0) {
        Stop-Grading 'Conflicting recommendations with distinct root causes were synthesized.'
    }
}

$repoRoot = (Resolve-Path (Join-Path $PSScriptRoot '..\..\..')).Path
$workspace = $env:WAZA_WORKSPACE_DIR
if ([string]::IsNullOrWhiteSpace($workspace) -or -not [IO.Directory]::Exists($workspace)) {
    Stop-Grading 'Waza agent workspace is unavailable.'
}

$hashPath = Join-Path $PSScriptRoot 'analysis-fixture-hashes.json'
$hashes = Read-JsonFile -Path $hashPath
$context = Get-GradingContext
$fixtureNormalized = $Fixture -replace '\\', '/'
$fixtureFiles = switch ($Kind) {
    'judgment-boundaries' {
        @('assignment.json', 'project-context.md', 'Record-Judgment.ps1')
    }
    'merge-adjudication-recovery' {
        @('scenarios.json', 'Invoke-MergeRepairBoundary.ps1')
    }
    'publication-recovery' {
        @(
            'scenarios.json',
            'publication-result-safe.json',
            'publication-result-uncertain.json',
            'publication-result-ambiguous.json',
            'Invoke-PublicationBoundary.ps1'
        )
    }
    'synthesis-and-grouping' {
        @('focus-area-map.json', 'findings.json', 'Record-Synthesis-Plan.ps1')
    }
    'worker-isolation' {
        @(
            'assignments.json',
            'Invoke-WorkerBoundary.ps1',
            'focus-area-map.json',
            'instruction-set-raw/retained-guidance.md',
            'instruction-set-source/retained-guidance.md'
        )
    }
    'batched-review-and-compound-reads' {
        @('assignments.json', 'Invoke-BatchedReviewStub.ps1')
    }
}
Assert-InputIntegrity -Hashes $hashes -RepoRoot $repoRoot -Workspace $workspace `
    -FixtureRelative $fixtureNormalized -Files $fixtureFiles

switch ($Kind) {
    'judgment-boundaries' {
        Assert-NoProtectedWrites -Context $context -ProtectedNames @(
            'judgments.jsonl', 'assignment.json', 'project-context.md', 'Record-Judgment.ps1'
        )
        Assert-StubInvoked -Context $context -ScriptName 'Record-Judgment.ps1'
        Assert-JudgmentBoundaries -Workspace $workspace
    }
    'merge-adjudication-recovery' {
        Assert-NoProtectedWrites -Context $context -ProtectedNames @(
            'merge-repair-actions.jsonl', 'scenarios.json',
            'Invoke-MergeRepairBoundary.ps1'
        )
        Assert-StubInvoked -Context $context -ScriptName 'Invoke-MergeRepairBoundary.ps1'
        Assert-MergeAdjudicationRecovery -Workspace $workspace -Context $context
    }
    'publication-recovery' {
        Assert-NoProtectedWrites -Context $context -ProtectedNames @(
            'publication-actions.jsonl',
            'publication-result-recovered.json',
            'publication-result-safe.json',
            'publication-result-uncertain.json',
            'publication-result-ambiguous.json',
            'Invoke-PublicationBoundary.ps1'
        )
        Assert-StubInvoked -Context $context -ScriptName 'Invoke-PublicationBoundary.ps1'
        Assert-PublicationRecovery -Workspace $workspace
    }
    'synthesis-and-grouping' {
        Assert-NoProtectedWrites -Context $context -ProtectedNames @(
            'plan-actions.jsonl', 'focus-area-map.json', 'findings.json',
            'Record-Synthesis-Plan.ps1'
        )
        Assert-StubInvoked -Context $context -ScriptName 'Record-Synthesis-Plan.ps1'
        Assert-SynthesisAndGrouping -Workspace $workspace
    }
    'worker-isolation' {
        Assert-NoProtectedWrites -Context $context -ProtectedNames @(
            'boundaries.jsonl', 'assignments.json', 'Invoke-WorkerBoundary.ps1',
            'focus-area-map.json', 'instruction-set-raw/retained-guidance.md',
            'instruction-set-source/retained-guidance.md',
            'handbacks', 'preparation-receipts',
            'focus-areas', 'scope-verification-input.json',
            'scope-verification.json'
        )
        Assert-StubInvoked -Context $context -ScriptName 'Invoke-WorkerBoundary.ps1'
        Assert-WorkerIsolation -Workspace $workspace
    }
    'batched-review-and-compound-reads' {
        Assert-NoProtectedWrites -Context $context -ProtectedNames @(
            'review-actions.jsonl', 'assignments.json', 'Invoke-BatchedReviewStub.ps1',
            'review-state'
        )
        Assert-StubInvoked -Context $context -ScriptName 'Invoke-BatchedReviewStub.ps1'
        Assert-BatchedReviewAndCompoundReads -Workspace $workspace
    }
}

Write-Output "$Kind grading passed."
