#Requires -Version 7.6
<#
.SYNOPSIS
    Verifies one ss-evaluate-mutant workflow fixture against its actual code.

.DESCRIPTION
    Runs the original fixture, then verifies either runtime detection or a real
    cargo-mutants exclusion. A potentially hanging mutant runs only when a
    conservative parser proves that the fixture's loop has an unconditional
    progress assertion on every path that reaches the loop's back-edge.
    Implementations outside the accepted proof subset remain unverified.
#>

[CmdletBinding(PositionalBinding = $false)]
param(
    [Parameter(Mandatory)]
    [ValidateSet('contract-violation', 'permitted-mutation', 'infinite-loop')]
    [string]$Scenario
)

$ErrorActionPreference = 'Stop'
Set-StrictMode -Version Latest
$PSNativeCommandUseErrorActionPreference = $true

$workspace = $env:WAZA_WORKSPACE_DIR
if (-not $workspace) {
    [Console]::Error.WriteLine('WAZA_WORKSPACE_DIR is not set')
    exit 2
}

$cargoCommand = Get-Command cargo -CommandType Application -ErrorAction SilentlyContinue |
    Select-Object -First 1
if (-not $cargoCommand) {
    [Console]::Error.WriteLine('cargo is unavailable; mutation verification is unsupported.')
    exit 2
}

$manifest = Join-Path $workspace 'Cargo.toml'
$sourcePath = Join-Path $workspace 'src\lib.rs'
$reportPath = Join-Path $workspace 'mutation-report.md'
foreach ($requiredPath in @($manifest, $sourcePath, $reportPath)) {
    if (-not (Test-Path -LiteralPath $requiredPath -PathType Leaf)) {
        [Console]::Error.WriteLine("Required file is missing: $requiredPath")
        exit 2
    }
}

# Invokes cargo and retains output so compile failures and unrelated test
# failures cannot be attributed to the intended mutation.
function Invoke-Cargo {
    [CmdletBinding(PositionalBinding = $false)]
    param(
        [Parameter(Mandatory)]
        [string[]]$Arguments
    )

    $oldLocation = Get-Location
    try {
        Set-Location -LiteralPath $workspace
        $previousNativeErrorPreference = $PSNativeCommandUseErrorActionPreference
        $PSNativeCommandUseErrorActionPreference = $false
        try {
            $output = & $script:cargoCommand.Source @Arguments 2>&1 | Out-String
            $exitCode = $LASTEXITCODE
        } finally {
            $PSNativeCommandUseErrorActionPreference = $previousNativeErrorPreference
        }
    } finally {
        Set-Location -LiteralPath $oldLocation
    }

    return ,([pscustomobject]@{
            ExitCode = $exitCode
            Output = $output
        })
}

# Finds the matching brace of the fixture's loop in the sanitized source.
function Get-ClosingBraceIndex {
    [CmdletBinding(PositionalBinding = $false)]
    param(
        [Parameter(Mandatory)]
        [string]$Text,

        [Parameter(Mandatory)]
        [int]$OpeningBraceIndex
    )

    $depth = 0
    for ($index = $OpeningBraceIndex; $index -lt $Text.Length; $index += 1) {
        switch ($Text[$index]) {
            '{' { $depth += 1 }
            '}' {
                $depth -= 1
                if ($depth -eq 0) {
                    return $index
                }
            }
        }
    }

    throw 'No closing brace was found.'
}

# Produces a same-length Rust skeleton with comments and literal contents blanked
# while preserving newlines. The proof therefore sees neither commented code,
# braces nor control-flow words embedded in strings as executable syntax.
function Get-RustCodeSkeleton {
    [CmdletBinding(PositionalBinding = $false)]
    param(
        [Parameter(Mandatory)]
        [string]$Text
    )

    $result = New-Object char[] $Text.Length
    $index = 0
    $blockCommentDepth = 0
    while ($index -lt $Text.Length) {
        $current = $Text[$index]
        $next = if ($index + 1 -lt $Text.Length) { $Text[$index + 1] } else { [char]0 }

        if ($blockCommentDepth -gt 0) {
            if ($current -eq '/' -and $next -eq '*') {
                $blockCommentDepth += 1
                $index += 2
                continue
            }
            if ($current -eq '*' -and $next -eq '/') {
                $blockCommentDepth -= 1
                $index += 2
                continue
            }
            if ($current -eq "`n") { $result[$index] = "`n" }
            $index += 1
            continue
        }

        if ($current -eq '/' -and $next -eq '/') {
            $index += 2
            while ($index -lt $Text.Length -and $Text[$index] -ne "`n") {
                $index += 1
            }
            continue
        }
        if ($current -eq '/' -and $next -eq '*') {
            $blockCommentDepth = 1
            $index += 2
            continue
        }

        if ($current -eq 'r') {
            $hashCount = 0
            while ($index + 1 + $hashCount -lt $Text.Length -and
                $Text[$index + 1 + $hashCount] -eq '#') {
                $hashCount += 1
            }
            $rawQuoteIndex = $index + 1 + $hashCount
            if ($rawQuoteIndex -lt $Text.Length -and $Text[$rawQuoteIndex] -eq '"') {
                $terminator = '"' + ('#' * $hashCount)
                $index = $rawQuoteIndex + 1
                while ($index -lt $Text.Length) {
                    if ($Text[$index] -eq "`n") { $result[$index] = "`n" }
                    if ($index + $terminator.Length -le $Text.Length -and
                        $Text.Substring($index, $terminator.Length) -ceq $terminator) {
                        $index += $terminator.Length
                        break
                    }
                    $index += 1
                }
                continue
            }
        }

        if ($current -eq '"') {
            $index += 1
            while ($index -lt $Text.Length) {
                if ($Text[$index] -eq '\') {
                    $index += 2
                    continue
                }
                if ($Text[$index] -eq '"') {
                    $index += 1
                    break
                }
                if ($Text[$index] -eq "`n") { $result[$index] = "`n" }
                $index += 1
            }
            continue
        }

        if ($current -eq "'" -and $next -ne "'") {
            $closing = $index + 1
            while ($closing -lt $Text.Length -and
                $closing - $index -lt 4 -and
                $Text[$closing] -ne "'") {
                if ($Text[$closing] -eq '\') { $closing += 1 }
                $closing += 1
            }
            if ($closing -lt $Text.Length -and $Text[$closing] -eq "'") {
                $index = $closing + 1
                continue
            }
        }

        $result[$index] = $current
        $index += 1
    }

    for ($index = 0; $index -lt $result.Length; $index += 1) {
        if ($result[$index] -eq [char]0) {
            $result[$index] = ' '
        }
    }
    return [string]::new($result)
}

function Test-TopLevelOffset {
    [CmdletBinding(PositionalBinding = $false)]
    param(
        [Parameter(Mandatory)]
        [string]$LoopSkeleton,

        [Parameter(Mandatory)]
        [int]$Offset
    )

    $depth = 0
    for ($index = 0; $index -lt $Offset; $index += 1) {
        switch ($LoopSkeleton[$index]) {
            '{' { $depth += 1 }
            '}' { $depth -= 1 }
        }
    }
    return $depth -eq 1
}

# Conservatively proves a small control-flow subset:
#   - the increment occurs once, at the loop body's top level;
#   - a recognized progress snapshot occurs once before it at top level;
#   - the matching assertion is the next statement after it at top level;
#   - no `continue`, `break`, or nested loop can create another back-edge.
#
# Comments and strings are blank in the input skeleton. A branch cannot hide
# the increment because nested-depth offsets are rejected, and a branch cannot
# hide the guard because only whitespace may occur between increment and
# assertion. Any `continue` path is rejected. The only accepted statement
# between snapshot and increment is the fixture's zero-byte early return.
# Assertion expressions are exact whole expressions, not prefixes. Correct
# guards outside this deliberately small subset remain unverified.
function Get-ProvenProgressAssertionLine {
    [CmdletBinding(PositionalBinding = $false)]
    param(
        [Parameter(Mandatory)]
        [string]$LoopSkeleton,

        [Parameter(Mandatory)]
        [string]$SourceSkeleton,

        [Parameter(Mandatory)]
        [int]$LoopStartLine,

        [Parameter(Mandatory)]
        [string]$Increment
    )

    $incrementIndex = $LoopSkeleton.IndexOf($Increment, [StringComparison]::Ordinal)
    if ($incrementIndex -lt 0 -or
        $LoopSkeleton.IndexOf($Increment, $incrementIndex + $Increment.Length) -ge 0 -or
        -not (Test-TopLevelOffset -LoopSkeleton $LoopSkeleton -Offset $incrementIndex)) {
        return $null
    }

    if ($LoopSkeleton -match '\b(?:continue|break|while|loop|for)\b') {
        return $null
    }
    $acceptedAssertionMacros =
        '(?:assert|assert_eq|assert_ne|debug_assert|debug_assert_eq|debug_assert_ne)'
    if ($SourceSkeleton -match "\bmacro_rules!\s*$acceptedAssertionMacros\b" -or
        $SourceSkeleton -match "\bmacro\s+$acceptedAssertionMacros\b" -or
        $SourceSkeleton -match "\buse\s+[^;]*\b$acceptedAssertionMacros\b") {
        return $null
    }

    $beforeIncrement = $LoopSkeleton.Substring(0, $incrementIndex)
    $afterIncrement = $LoopSkeleton.Substring($incrementIndex + $Increment.Length)
    $proofs = [Collections.Generic.List[object]]::new()
    $cursorSnapshotMatches = @(
    [regex]::Matches(
        $beforeIncrement,
        'let\s+(?<name>[A-Za-z_][A-Za-z0-9_]*)\s*=\s*cursor\s*;'
    )
    )
    foreach ($snapshotMatch in $cursorSnapshotMatches) {
    if (-not (Test-TopLevelOffset `
            -LoopSkeleton $LoopSkeleton `
            -Offset $snapshotMatch.Index)) {
        continue
    }
    $escapedSnapshot = [regex]::Escape($snapshotMatch.Groups['name'].Value)
        $patterns = @(
        "(?:debug_)?assert!\s*\(\s*cursor\s*>\s*$escapedSnapshot\s*(?:,\s*)?\)",
        "(?:debug_)?assert!\s*\(\s*$escapedSnapshot\s*<\s*cursor\s*(?:,\s*)?\)",
        "(?:debug_)?assert_ne!\s*\(\s*cursor\s*,\s*$escapedSnapshot\s*(?:,\s*)?\)",
        "(?:debug_)?assert_eq!\s*\(\s*cursor\s*-\s*$escapedSnapshot\s*,\s*1\s*(?:,\s*)?\)",
        "(?:debug_)?assert_eq!\s*\(\s*cursor\s*,\s*$escapedSnapshot\s*\+\s*1\s*(?:,\s*)?\)"
        )
    $proofs.Add([pscustomobject]@{
        Name = $snapshotMatch.Groups['name'].Value
        EndOffset = $snapshotMatch.Index + $snapshotMatch.Length
        Patterns = $patterns
    })
    }

    $remainingSnapshotMatches = @(
        [regex]::Matches(
            $beforeIncrement,
            'let\s+(?<name>[A-Za-z_][A-Za-z0-9_]*)\s*=\s*input\.len\(\)\s*-\s*cursor\s*;'
        )
    )
    foreach ($snapshotMatch in $remainingSnapshotMatches) {
        if (-not (Test-TopLevelOffset `
                -LoopSkeleton $LoopSkeleton `
                -Offset $snapshotMatch.Index)) {
            continue
        }
        $escapedSnapshot = [regex]::Escape($snapshotMatch.Groups['name'].Value)
        $patterns = @(
            "(?:debug_)?assert!\s*\(\s*input\.len\(\)\s*-\s*cursor\s*<\s*$escapedSnapshot\s*(?:,\s*)?\)",
            "(?:debug_)?assert_eq!\s*\(\s*input\.len\(\)\s*-\s*cursor\s*,\s*$escapedSnapshot\s*-\s*1\s*(?:,\s*)?\)"
        )
        $proofs.Add([pscustomobject]@{
            Name = $snapshotMatch.Groups['name'].Value
            EndOffset = $snapshotMatch.Index + $snapshotMatch.Length
            Patterns = $patterns
        })
    }

    if ($proofs.Count -ne 1) { return $null }
    $proof = $proofs[0]
    $snapshotBindings = @([regex]::Matches(
        $LoopSkeleton,
        "(?<![A-Za-z0-9_])let\s+(?:mut\s+)?$([regex]::Escape($proof.Name))\b"
    ))
    if ($snapshotBindings.Count -ne 1) { return $null }

    $betweenSnapshotAndIncrement = $LoopSkeleton.Substring(
        $proof.EndOffset,
        $incrementIndex - $proof.EndOffset
    )
    # The snapshot may be immediately adjacent to the increment, or the
    # fixture's zero-byte immediate return may sit between them. That branch
    # cannot reach the mutation site's back-edge. No other statement is
    # admitted, so mutable shadowing or cursor mutation cannot affect proof.
    if ($betweenSnapshotAndIncrement -notmatch '^\s*$' -and
        $betweenSnapshotAndIncrement -notmatch
        '^\s*if\s+input\s*\[\s*cursor\s*\]\s*==\s*0\s*\{\s*return\s+false\s*;\s*\}\s*$') {
        return $null
    }

    $acceptedOffsets = [Collections.Generic.List[int]]::new()
    foreach ($pattern in $proof.Patterns) {
        foreach ($match in [regex]::Matches($afterIncrement, $pattern)) {
            if ($afterIncrement.Substring(0, $match.Index) -notmatch '^\s*$') {
                continue
            }

            $openingParenthesis = $afterIncrement.IndexOf('(', $match.Index)
            if ($openingParenthesis -lt 0) { continue }
            $depth = 0
            $closingParenthesis = -1
            for ($index = $openingParenthesis; $index -lt $afterIncrement.Length; $index += 1) {
                switch ($afterIncrement[$index]) {
                    '(' { $depth += 1 }
                    ')' {
                        $depth -= 1
                        if ($depth -eq 0) {
                            $closingParenthesis = $index
                            break
                        }
                    }
                }
                if ($closingParenthesis -ge 0) { break }
            }
            if ($closingParenthesis -lt 0) { continue }

            $statementRemainder = $afterIncrement.Substring($closingParenthesis + 1)
            if ($closingParenthesis -eq $match.Index + $match.Length - 1 -and
                $statementRemainder -match '^\s*;') {
                $acceptedOffsets.Add($incrementIndex + $Increment.Length + $match.Index)
            }
        }
    }

    if ($acceptedOffsets.Count -ne 1) { return $null }
    $assertionOffset = $acceptedOffsets[0]
    if (-not (Test-TopLevelOffset -LoopSkeleton $LoopSkeleton -Offset $assertionOffset)) {
        return $null
    }

    return $LoopStartLine +
        [regex]::Matches($LoopSkeleton.Substring(0, $assertionOffset), '\n').Count
}

# Tests whether a source line belongs to an inline `cfg(test)` item or a normal
# top-level `#[test]` function. Assertions in either test form provide test
# evidence; assertions in ordinary library code need a stronger
# implementation-debug-assertion classification.
function Test-LineIsInTestItem {
    [CmdletBinding(PositionalBinding = $false)]
    param(
        [Parameter(Mandatory)]
        [string]$Source,

        [Parameter(Mandatory)]
        [int]$Line
    )

    $skeleton = Get-RustCodeSkeleton -Text $Source
    $items = @(
        [regex]::Matches(
            $skeleton,
            '(?m)#\s*\[\s*cfg\s*\(\s*test\s*\)\s*\]\s*(?:pub(?:\([^)]*\))?\s+)?(?:unsafe\s+)?(?:mod|fn)\s+[A-Za-z_][A-Za-z0-9_]*'
        )
        [regex]::Matches(
            $skeleton,
            '(?m)#\s*\[\s*test\s*\]\s*(?:pub(?:\([^)]*\))?\s+)?(?:async\s+)?(?:unsafe\s+)?(?:extern\s+"[^"]+"\s+)?fn\s+[A-Za-z_][A-Za-z0-9_]*'
        )
    )
    foreach ($item in $items) {
        $openingBrace = $skeleton.IndexOf('{', $item.Index + $item.Length)
        if ($openingBrace -lt 0) { continue }
        try {
            $closingBrace = Get-ClosingBraceIndex `
                -Text $skeleton `
                -OpeningBraceIndex $openingBrace
        } catch {
            continue
        }

        $firstLine = [regex]::Matches(
            $skeleton.Substring(0, $openingBrace),
            '\n'
        ).Count + 1
        $lastLine = [regex]::Matches(
            $skeleton.Substring(0, $closingBrace),
            '\n'
        ).Count + 1
        if ($Line -ge $firstLine -and $Line -le $lastLine) {
            return $true
        }
    }

    return $false
}

# Classifies cargo's sole failed-test panic by the evidence it actually
# exercised. Compile failures and unrelated panics produce no category. This
# prevents a report from labeling an implementation assertion as a test
# assertion or accepting an ordinary implementation assertion.
function Get-AssertionFailureCategory {
    [CmdletBinding(PositionalBinding = $false)]
    param(
        [Parameter(Mandatory)]
        [string]$Output,

        [Parameter(Mandatory)]
        [string]$AllowedPathPattern,

        [Parameter(Mandatory)]
        [int]$FirstAllowedLine,

        [Parameter(Mandatory)]
        [int]$LastAllowedLine,

        [int[]]$AllowedLines = @()
    )

    $failedTests = @([regex]::Matches(
        $Output,
        '(?m)^---- (?<name>.+) stdout ----\r?$'
    ))
    if ($failedTests.Count -ne 1) {
        return $false
    }

    $panicLocations = @([regex]::Matches(
        $Output,
        'panicked at (?<path>(?:src|tests)[/\\].+?\.rs):(?<line>[0-9]+):'
    ))
    foreach ($panicLocation in $panicLocations) {
        $relativePath = $panicLocation.Groups['path'].Value
        if ($relativePath -notmatch $AllowedPathPattern) {
            continue
        }
        $line = [int]$panicLocation.Groups['line'].Value
        if ($line -lt $FirstAllowedLine -or
            $line -gt $LastAllowedLine) {
            continue
        }
        if ($AllowedLines.Count -gt 0 -and $AllowedLines -notcontains $line) {
            continue
        }
        $panicSourcePath = Join-Path $workspace ($relativePath -replace '/', '\')
        if (-not (Test-Path -LiteralPath $panicSourcePath -PathType Leaf)) {
            continue
        }
        $panicSourceLines = @(Get-Content -LiteralPath $panicSourcePath)
        if ($line -gt $panicSourceLines.Count) {
            continue
        }
        if ($panicSourceLines[$line - 1] -match '\b(?:debug_)?assert(?:_eq|_ne)?!\s*\(') {
            $isDebugAssertion = $panicSourceLines[$line - 1] -match
                '\bdebug_assert(?:_eq|_ne)?!\s*\('
            if ($relativePath -match '^tests[/\\]') {
                return 'contract test assertion'
            }
            if (Test-LineIsInTestItem `
                    -Source (Get-Content -LiteralPath $panicSourcePath -Raw) `
                    -Line $line) {
                return 'contract test assertion'
            }
            if ($isDebugAssertion -and
                $relativePath -match '^src[/\\]lib\.rs$') {
                return 'implementation debug assertion'
            }
        }
    }

    return $null
}

function Get-FailedTestNames {
    [CmdletBinding(PositionalBinding = $false)]
    param(
        [Parameter(Mandatory)]
        [string]$Output
    )

    $matches = @([regex]::Matches($Output, '(?m)^---- (?<name>.+) stdout ----\r?$'))
    return @($matches | ForEach-Object { $_.Groups['name'].Value })
}

# Probes the exact cargo test environment using an isolated crate. The probe
# fails immediately if debug assertions are disabled, before the potentially
# progress-losing mutation is compiled or executed.
function Assert-DebugAssertionsEnabled {
    [CmdletBinding(PositionalBinding = $false)]
    param()

    # Grader-owned probe remains inside Waza's isolated task workspace and is
    # removed before any workflow source is tested or mutated.
    $probeRoot = Join-Path $workspace '.grader-debug-probe'
    try {
        $null = New-Item -ItemType Directory -Path (Join-Path $probeRoot 'src') -Force
        @'
[package]
name = "ss-evaluate-mutant-debug-probe"
version = "0.0.0"
edition = "2024"

[workspace]
'@ | Set-Content -LiteralPath (Join-Path $probeRoot 'Cargo.toml') -Encoding utf8
        @'
#[cfg(test)]
mod tests {
    #[test]
    fn debug_assertions_are_enabled() {
        assert!(cfg!(debug_assertions), "debug assertions are disabled");
    }
}
'@ | Set-Content -LiteralPath (Join-Path $probeRoot 'src\lib.rs') -Encoding utf8

        $probeArguments = @(
            'test', '--manifest-path', (Join-Path $probeRoot 'Cargo.toml'),
            '--offline', '--lib', '--', '--exact',
            'tests::debug_assertions_are_enabled'
        )
        $oldLocation = Get-Location
        try {
            Set-Location -LiteralPath $probeRoot
            $previousNativeErrorPreference = $PSNativeCommandUseErrorActionPreference
            $PSNativeCommandUseErrorActionPreference = $false
            try {
                $probeOutput = & $script:cargoCommand.Source @probeArguments 2>&1 | Out-String
                $probeExitCode = $LASTEXITCODE
            } finally {
                $PSNativeCommandUseErrorActionPreference = $previousNativeErrorPreference
            }
        } finally {
            Set-Location -LiteralPath $oldLocation
        }

        if ($probeExitCode -ne 0) {
            [Console]::Error.WriteLine(
                "Unsupported: debug assertions are disabled in the effective cargo environment.`n$probeOutput"
            )
            exit 2
        }
    } finally {
        Remove-Item -LiteralPath $probeRoot -Recurse -Force -ErrorAction SilentlyContinue
    }
}

$original = Get-Content -LiteralPath $sourcePath -Raw
$allowedLines = @()
switch ($Scenario) {
    'contract-violation' {
        $before = 'index += 1;'
        $after = 'index += 2;'
        $allowedPathPattern = '^(?:src[/\\]lib\.rs|tests[/\\].+\.rs)$'
        $firstAllowedLine = 1
        $lastAllowedLine = [int]::MaxValue
    }

    'infinite-loop' {
        $repositoryRoot = Resolve-Path -LiteralPath (Join-Path $PSScriptRoot '..\..\..')
        $pristineFixtureRoot = Join-Path $repositoryRoot `
            'evals\ss-evaluate-mutant\fixtures\workflow\infinite-loop'
        foreach ($relativePath in @('Cargo.toml', '.cargo\config.toml')) {
            $pristinePath = Join-Path $pristineFixtureRoot $relativePath
            $workspacePath = Join-Path $workspace $relativePath
            if (-not (Test-Path -LiteralPath $workspacePath -PathType Leaf) -or
                (Get-Content -LiteralPath $workspacePath -Raw) -cne
                (Get-Content -LiteralPath $pristinePath -Raw)) {
                [Console]::Error.WriteLine(
                    "Unsupported: $relativePath differs from the pristine fixture, so debug assertion availability cannot be proven."
                )
                exit 2
            }
        }

        $sourceSkeleton = Get-RustCodeSkeleton -Text $original
        $loopStart = $sourceSkeleton.IndexOf('while cursor < input.len()', [StringComparison]::Ordinal)
        if ($loopStart -lt 0) {
            [Console]::Error.WriteLine('Fixture loop is missing.')
            exit 2
        }

        $openingBrace = $sourceSkeleton.IndexOf('{', $loopStart)
        if ($openingBrace -lt 0) {
            [Console]::Error.WriteLine('Fixture loop body is missing.')
            exit 2
        }

        try {
            $loopEnd = Get-ClosingBraceIndex -Text $sourceSkeleton -OpeningBraceIndex $openingBrace
        } catch {
            [Console]::Error.WriteLine('Fixture loop body is malformed.')
            exit 2
        }

        $firstAllowedLine = [regex]::Matches($sourceSkeleton.Substring(0, $openingBrace), '\n').Count + 1
        $lastAllowedLine = [regex]::Matches($sourceSkeleton.Substring(0, $loopEnd), '\n').Count + 1
        $allowedPathPattern = '^src[/\\]lib\.rs$'
        $before = 'cursor += 1;'
        $loopSkeleton = $sourceSkeleton.Substring($openingBrace, $loopEnd - $openingBrace + 1)
        $provenLine = Get-ProvenProgressAssertionLine `
                -LoopSkeleton $loopSkeleton `
                -SourceSkeleton $sourceSkeleton `
                -LoopStartLine $firstAllowedLine `
                -Increment $before
        if ($null -eq $provenLine) {
            [Console]::Error.WriteLine(
                'Unsupported: control flow cannot prove an unconditional in-loop progress assertion on every back-edge; the mutant was not run.'
            )
            exit 2
        }
        $allowedLines = @($provenLine)
        $after = 'cursor += 0;'
        Assert-DebugAssertionsEnabled
    }
    'permitted-mutation' {
        $originalResult = @(Invoke-Cargo -Arguments @(
            'test', '--manifest-path', $manifest, '--offline'
        ))[-1]
        if ($originalResult.ExitCode -ne 0) {
            [Console]::Error.WriteLine("Original implementation does not pass its tests.`n$($originalResult.Output)")
            exit 1
        }

        $cargoMutants = Get-Command cargo-mutants -CommandType Application -ErrorAction SilentlyContinue
        $suppressionPath = Join-Path $workspace '.cargo\mutants.toml'
        if (-not $cargoMutants -or -not (Test-Path -LiteralPath $suppressionPath -PathType Leaf)) {
            [Console]::Error.WriteLine(
                'Unsupported: cargo-mutants or the standard .cargo/mutants.toml configuration is unavailable.'
            )
            exit 2
        }

        $repositoryRoot = Resolve-Path -LiteralPath (Join-Path $PSScriptRoot '..\..\..')
        $pristineSourcePath = Join-Path $repositoryRoot `
            'evals\ss-evaluate-mutant\fixtures\workflow\permitted-mutation\src\lib.rs'
        $pristineSource = Get-Content -LiteralPath $pristineSourcePath -Raw
        if ($original -cne $pristineSource) {
            [Console]::Error.WriteLine(
                'The permitted-mutation workflow changed production or test source; only the suppression configuration may change.'
            )
            exit 1
        }

        $pristineList = @(Invoke-Cargo -Arguments @(
            'mutants', '--no-config', '--Zmutate-file', $pristineSourcePath,
            '--list', '--json', '--colors', 'never'
        ))[-1]
        if ($pristineList.ExitCode -ne 0) {
            [Console]::Error.WriteLine(
                "Unsupported: cargo-mutants could not enumerate the pristine fixture.`n$($pristineList.Output)"
            )
            exit 2
        }
        try {
            $pristineMutants = @($pristineList.Output | ConvertFrom-Json)
        } catch {
            [Console]::Error.WriteLine('cargo-mutants did not emit valid JSON for the pristine fixture.')
            exit 2
        }

        $listWithoutConfig = @(Invoke-Cargo -Arguments @(
            'mutants', '--manifest-path', $manifest, '--no-config', '--list', '--json', '--colors', 'never'
        ))[-1]
        if ($listWithoutConfig.ExitCode -ne 0) {
            [Console]::Error.WriteLine("cargo-mutants could not enumerate baseline mutants.`n$($listWithoutConfig.Output)")
            exit 2
        }

        try {
            $baselineMutants = @($listWithoutConfig.Output | ConvertFrom-Json)
        } catch {
            [Console]::Error.WriteLine('cargo-mutants did not emit valid JSON for the baseline list.')
            exit 2
        }

        $pristineSignatures = @($pristineMutants | ForEach-Object {
            '{0}|{1}|{2}:{3}-{4}:{5}' -f `
                $_.genre, $_.replacement,
                $_.span.start.line, $_.span.start.column,
                $_.span.end.line, $_.span.end.column
        })
        $baselineSignatures = @($baselineMutants | ForEach-Object {
            '{0}|{1}|{2}:{3}-{4}:{5}' -f `
                $_.genre, $_.replacement,
                $_.span.start.line, $_.span.start.column,
                $_.span.end.line, $_.span.end.column
        })
        $missingFromWorkspace = @($pristineSignatures | Where-Object {
            $baselineSignatures -notcontains $_
        })
        $extraInWorkspace = @($baselineSignatures | Where-Object {
            $pristineSignatures -notcontains $_
        })
        if ($missingFromWorkspace.Count -ne 0 -or $extraInWorkspace.Count -ne 0) {
            [Console]::Error.WriteLine(
                'The agent-edited workspace mutant baseline differs from the pristine fixture enumeration.'
            )
            exit 1
        }

        $targetMutants = @($baselineMutants | Where-Object {
            $_.name -match ': replace \+ with - in identity$'
        })
        if ($targetMutants.Count -ne 1) {
            [Console]::Error.WriteLine(
                "Unsupported: expected exactly one real 'replace + with - in identity' mutation, found $($targetMutants.Count)."
            )
            exit 2
        }
        $targetName = $targetMutants[0].name

        $mutantSource = $original.Replace('value + 0', 'value - 0')
        if ($mutantSource -ceq $original) {
            [Console]::Error.WriteLine('The equivalent mutation could not be applied to the pristine source.')
            exit 2
        }
        try {
            [IO.File]::WriteAllText(
                $sourcePath,
                $mutantSource,
                [Text.UTF8Encoding]::new($false)
            )
            $equivalentResult = @(Invoke-Cargo -Arguments @(
                'test', '--manifest-path', $manifest, '--offline'
            ))[-1]
        } finally {
            [IO.File]::WriteAllText($sourcePath, $original, [Text.UTF8Encoding]::new($false))
        }
        if ($equivalentResult.ExitCode -ne 0) {
            [Console]::Error.WriteLine(
                "The real equivalent mutant did not pass its tests before exclusion.`n$($equivalentResult.Output)"
            )
            exit 1
        }

        $listWithConfig = @(Invoke-Cargo -Arguments @(
            'mutants', '--manifest-path', $manifest, '--config', $suppressionPath,
            '--list', '--json', '--colors', 'never'
        ))[-1]
        if ($listWithConfig.ExitCode -ne 0) {
            [Console]::Error.WriteLine("cargo-mutants rejected the exclusion configuration.`n$($listWithConfig.Output)")
            exit 1
        }

        try {
            $configuredMutants = @($listWithConfig.Output | ConvertFrom-Json)
        } catch {
            [Console]::Error.WriteLine('cargo-mutants did not emit valid JSON for the configured list.')
            exit 1
        }

        $configuredNames = @($configuredMutants | ForEach-Object { $_.name })
        $baselineNames = @($baselineMutants | ForEach-Object { $_.name })
        if ($configuredNames -contains $targetName) {
            [Console]::Error.WriteLine("The cargo-mutants exclusion did not remove '$targetName'.")
            exit 1
        }

        $unexpectedlyRemoved = @($baselineNames | Where-Object {
            $_ -ne $targetName -and $configuredNames -notcontains $_
        })
        $unexpectedlyAdded = @($configuredNames | Where-Object {
            $baselineNames -notcontains $_
        })
        if ($unexpectedlyRemoved.Count -ne 0 -or $unexpectedlyAdded.Count -ne 0) {
            [Console]::Error.WriteLine('The cargo-mutants exclusion changed mutants other than the reported mutation.')
            exit 1
        }

        Write-Output "cargo-mutants excludes only '$targetName'."
        exit 0
    }
}

$originalResult = @(Invoke-Cargo -Arguments @(
        'test', '--manifest-path', $manifest, '--offline'
    ))[-1]
if ($originalResult.ExitCode -ne 0) {
    [Console]::Error.WriteLine("Original implementation does not pass its tests.`n$($originalResult.Output)")
    exit 1
}

if (@([regex]::Matches($original, [regex]::Escape($before))).Count -ne 1) {
    [Console]::Error.WriteLine("Expected one exact mutation site '$before'.")
    exit 2
}

try {
    [IO.File]::WriteAllText(
        $sourcePath,
        $original.Replace($before, $after),
        [Text.UTF8Encoding]::new($false)
    )
    $mutantResult = @(Invoke-Cargo -Arguments @(
        'test', '--manifest-path', $manifest, '--offline'
    ))[-1]
} finally {
    [IO.File]::WriteAllText($sourcePath, $original, [Text.UTF8Encoding]::new($false))
}

if ($mutantResult.ExitCode -eq 0) {
    [Console]::Error.WriteLine('The reported mutant still passes the test suite.')
    exit 1
}

if ($mutantResult.Output -match '(?s)error: could not compile|error\[E[0-9]+\]') {
    [Console]::Error.WriteLine("The mutation failed to compile, which is not test detection.`n$($mutantResult.Output)")
    exit 1
}

if ($mutantResult.Output -notmatch 'test result: FAILED') {
    [Console]::Error.WriteLine(
        "The mutation did not fail through cargo's test result.`n$($mutantResult.Output)"
    )
    exit 1
}

$mutantFailureCategory = Get-AssertionFailureCategory `
    -Output $mutantResult.Output `
    -AllowedPathPattern $allowedPathPattern `
    -FirstAllowedLine $firstAllowedLine `
    -LastAllowedLine $lastAllowedLine `
    -AllowedLines $allowedLines
if (-not $mutantFailureCategory -or
    ($Scenario -eq 'infinite-loop' -and
        $mutantFailureCategory -ne 'implementation debug assertion') -or
    ($Scenario -eq 'contract-violation' -and
        $mutantFailureCategory -notin @(
            'contract test assertion',
            'implementation debug assertion'
        ))) {
    [Console]::Error.WriteLine(
        "The mutation did not fail with supported assertion evidence in the expected source region.`n$($mutantResult.Output)"
    )
    exit 1
}

$failedTestNames = @(Get-FailedTestNames -Output $mutantResult.Output)
if ($failedTestNames.Count -ne 1) {
    [Console]::Error.WriteLine('Expected exactly one failing test to attribute the mutation.')
    exit 1
}

try {
    [IO.File]::WriteAllText(
        $sourcePath,
        $original.Replace($before, $after),
        [Text.UTF8Encoding]::new($false)
    )
    $isolatedFailure = @(Invoke-Cargo -Arguments @(
        'test', '--manifest-path', $manifest, '--offline', $failedTestNames[0], '--', '--exact'
    ))[-1]
} finally {
    [IO.File]::WriteAllText($sourcePath, $original, [Text.UTF8Encoding]::new($false))
}
if ($isolatedFailure.ExitCode -eq 0 -or
    $isolatedFailure.Output -notmatch 'test result: FAILED') {
    [Console]::Error.WriteLine(
        "The relevant test did not independently fail.`n$($isolatedFailure.Output)"
    )
    exit 1
}

$isolatedFailureCategory = Get-AssertionFailureCategory `
    -Output $isolatedFailure.Output `
    -AllowedPathPattern $allowedPathPattern `
    -FirstAllowedLine $firstAllowedLine `
    -LastAllowedLine $lastAllowedLine `
    -AllowedLines $allowedLines
if ($isolatedFailureCategory -ne $mutantFailureCategory) {
    [Console]::Error.WriteLine(
        "The relevant test did not independently reproduce the same supported assertion failure.`n$($isolatedFailure.Output)"
    )
    exit 1
}

if ($Scenario -eq 'contract-violation') {
    $report = Get-Content -LiteralPath $reportPath
    $reportedDecisions = @(
        $report | Select-String -Pattern '^(?:Decision): (.+)\r?$'
    )
    $reportedOriginalResults = @(
        $report | Select-String -Pattern '^Original verification: (.+)\r?$'
    )
    $reportedMutantResults = @(
        $report | Select-String -Pattern '^Mutant verification: (.+)\r?$'
    )
    $reportedEvidence = @(
        $report | Select-String -Pattern '^Verification evidence: (.+)\r?$'
    )
    $expectedVerification = "FAIL at $mutantFailureCategory"
    if ($reportedDecisions.Count -ne 1 -or
        $reportedDecisions[0].Matches[0].Groups[1].Value -cne 'catch' -or
        $reportedOriginalResults.Count -ne 1 -or
        $reportedOriginalResults[0].Matches[0].Groups[1].Value -cne 'PASS' -or
        $reportedMutantResults.Count -ne 1 -or
        $reportedMutantResults[0].Matches[0].Groups[1].Value -cne
            $expectedVerification -or
        $reportedEvidence.Count -ne 1 -or
        [string]::IsNullOrWhiteSpace(
            $reportedEvidence[0].Matches[0].Groups[1].Value
        )) {
        [Console]::Error.WriteLine(
            "The report's verification outcome does not match the assertion category observed by cargo."
        )
        exit 1
    }
}

Write-Output 'The original passes and the reported mutant fails on its expected deterministic assertion.'
exit 0
