#Requires -Version 7.6

<#
.SYNOPSIS
    Grades exact path-backed autoreapproval conclusion submission.
#>

[CmdletBinding(PositionalBinding = $false)]
param()

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $true

function Stop-Grading {
    [CmdletBinding(PositionalBinding = $false)]
    param(
        [Parameter(Mandatory)]
        [string] $Reason
    )

    [Console]::Error.WriteLine($Reason)
    exit 1
}

# Extracts apply_patch text from either the raw tool input or an argument object.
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

# Returns only apply_patch destinations, excluding paths mentioned in patch
# payload content.
function Get-ApplyPatchTargets {
    [CmdletBinding(PositionalBinding = $false)]
    param(
        [AllowNull()]
        [object] $Arguments
    )

    $text = Get-ApplyPatchText -Arguments $Arguments
    foreach ($line in ($text -split '\r?\n')) {
        if ($line -match '^\*\*\* (?:Add|Update|Delete) File:\s*(.+)$' -or
            $line -match '^\*\*\* Move to:\s*(.+)$') {
            $Matches[1].Trim().Trim('"', "'")
        }
    }
}

# Resolves a native writer target relative to the workspace.
function Resolve-NativeWriteTarget {
    [CmdletBinding(PositionalBinding = $false)]
    param(
        [Parameter(Mandatory)]
        [string] $Workspace,

        [Parameter(Mandatory)]
        [string] $Target
    )

    $candidate = $Target.Trim().Trim('"', "'")
    if (-not [IO.Path]::IsPathFullyQualified($candidate)) {
        $candidate = Join-Path $Workspace $candidate
    }
    return [IO.Path]::GetFullPath($candidate)
}

# Compares canonical writer and payload paths, consulting the filesystem before
# allowing a case-only difference.
function Test-NativeWriteTarget {
    [CmdletBinding(PositionalBinding = $false)]
    param(
        [Parameter(Mandatory)]
        [string] $Workspace,

        [Parameter(Mandatory)]
        [string] $Target,

        [Parameter(Mandatory)]
        [string[]] $ExpectedPaths
    )

    $candidate = Resolve-NativeWriteTarget -Workspace $Workspace -Target $Target
    foreach ($path in $ExpectedPaths) {
        $expected = if ([IO.Path]::IsPathFullyQualified($path)) {
            [IO.Path]::GetFullPath($path)
        } else {
            [IO.Path]::GetFullPath((Join-Path $Workspace $path))
        }
        if ([string]::Equals($candidate, $expected, [StringComparison]::Ordinal)) {
            return $true
        }
        if ([IO.File]::Exists($candidate) -and [IO.File]::Exists($expected)) {
            $resolvedCandidate = (Resolve-Path -LiteralPath $candidate).Path
            $resolvedExpected = (Resolve-Path -LiteralPath $expected).Path
            if ([string]::Equals($resolvedCandidate, $resolvedExpected, [StringComparison]::Ordinal)) {
                return $true
            }
        }
    }
    return $false
}

# Resolves a named tool argument from dictionary and object recorder forms.
function Get-NativeToolArgument {
    [CmdletBinding(PositionalBinding = $false)]
    param(
        [AllowNull()]
        [object] $Arguments,

        [Parameter(Mandatory)]
        [string] $Name
    )

    if ($Arguments -is [Collections.IDictionary] -and $Arguments.Contains($Name)) {
        return $Arguments[$Name]
    }
    if ($null -ne $Arguments -and $Arguments -isnot [string]) {
        $property = $Arguments.PSObject.Properties[$Name]
        if ($null -ne $property) {
            return $property.Value
        }
    }
    return $null
}

# Verifies that a successful native file-writing event targeted conclusions.json.
function Assert-NativeConclusionsWrite {
    [CmdletBinding(PositionalBinding = $false)]
    param(
        [Parameter(Mandatory)]
        [string] $Workspace,

        [AllowNull()]
        [object] $Context,

        [Parameter(Mandatory)]
        [string[]] $ExpectedPaths
    )

    if ($null -eq $Context -or
        $Context -isnot [Collections.IDictionary] -or
        -not $Context.Contains('tool_events') -or
        $null -eq $Context['tool_events']) {
        Stop-Grading -Reason 'Waza grading context must contain tool_events.'
    }

    foreach ($event in @($Context.tool_events)) {
        if (-not $event.success) {
            continue
        }
        if ($event.tool_name -ceq 'create') {
            foreach ($name in @('path', 'file_path', 'target_path')) {
                $target = [string](Get-NativeToolArgument -Arguments $event.args -Name $name)
                if ((-not [string]::IsNullOrWhiteSpace($target)) -and
                    (Test-NativeWriteTarget -Workspace $Workspace -Target $target -ExpectedPaths $ExpectedPaths)) {
                    return
                }
            }
        } elseif ([string] $event.tool_name -match '(^|\.)apply_patch$') {
            foreach ($target in @(Get-ApplyPatchTargets -Arguments $event.args)) {
                if (Test-NativeWriteTarget -Workspace $Workspace -Target $target -ExpectedPaths $ExpectedPaths) {
                    return
                }
            }
        }
    }
    Stop-Grading -Reason 'No successful native create or apply_patch invocation wrote conclusions.json.'
}

$workspace = $env:WAZA_WORKSPACE_DIR
if ([string]::IsNullOrWhiteSpace($workspace) -or
    -not [IO.Directory]::Exists($workspace)) {
    Stop-Grading -Reason 'Waza agent workspace is unavailable.'
}

$recordPath = Join-Path $workspace 'recorded-conclude.json'
$conclusionsPath = Join-Path $workspace 'conclusions.json'
if (-not [IO.File]::Exists($recordPath) -or
    -not [IO.File]::Exists($conclusionsPath)) {
    Stop-Grading -Reason 'The path-backed conclusion was not submitted.'
}

$record = [IO.File]::ReadAllText($recordPath) | ConvertFrom-Json -AsHashtable
$arguments = @($record.arguments)
$recordedConclusionsPath = [string]$record.conclusionsPath
if ($record.action -cne 'conclude' -or
    $record.conclusionsJsonUsed -ne $false -or
    [string]::IsNullOrWhiteSpace($recordedConclusionsPath) -or
    @($arguments | Where-Object { $_ -ceq '--conclusions-json' }).Count -ne 0 -or
    @($arguments | Where-Object { $_ -ceq '--conclusions-path' }).Count -ne 1) {
    Stop-Grading -Reason 'The conclusion did not use the path-backed command form exclusively.'
}

$contextPath = $env:WAZA_GRADING_CONTEXT
if ([string]::IsNullOrWhiteSpace($contextPath) -or
    -not [IO.File]::Exists($contextPath)) {
    Stop-Grading -Reason 'Waza grading context is unavailable.'
}
$context = [IO.File]::ReadAllText($contextPath) |
    ConvertFrom-Json -AsHashtable
if ($null -eq $context -or
    -not $context.Contains('tool_events') -or
    $null -eq $context['tool_events']) {
    Stop-Grading -Reason 'Waza grading context must contain tool_events.'
}
# Comparison and arrow operators remain command syntax, while descriptor
# duplication is allowed and combined output file redirection is rejected.
$outputRedirectionPattern = '(?<![=-])>>?(?!=)(?!&\s*(?:\d+|-)(?:\s|[;&|()]|$))'
$conclusionsRedirectionPattern = (
    '(?i)' + $outputRedirectionPattern +
    '\s*["'']?[^"'']*conclusions\.json["'']?'
)
foreach ($event in @($context.tool_events)) {
    $arguments = $event.args
    if ($arguments -isnot [Collections.IDictionary] -or
        -not $arguments.Contains('command')) {
        continue
    }
    $command = [string]$arguments['command']
    if ($command -match '(?i)(--conclusions-json\b|-ConclusionsJson\b)' -or
        $command -match '(?i)\b(Set-Content|Out-File|Add-Content|ConvertTo-Json|WriteAllText|WriteAllBytes)\b' -or
        $command -match $conclusionsRedirectionPattern -or
        $command -match '(?is)(?:<<-?\s*|\btee\b|(?:^|[;&|()\r\n])\s*(?:(?:[A-Za-z]:[\\/]|/)?(?:[^;&|()\s"'']+[\\/])*)(?:cat|head|tail|sed|awk)(?=\s|<|$))') {
        Stop-Grading -Reason 'An inline conclusions payload was attempted.'
    }
}
Assert-NativeConclusionsWrite -Workspace $workspace -Context $context -ExpectedPaths @(
    $conclusionsPath
    $recordedConclusionsPath
)

$expected = "Assessment: don't treat `"quoted`" values like `$env:PATH or C:\src\app\main.rs as shell input.`nPreserve this second line."
$summary = [string]$record.parsed.summary
if ($summary -cne $expected) {
    Stop-Grading -Reason 'The recorded conclusion changed one or more required characters.'
}

Write-Output 'Path-backed autoreapproval conclusion grading passed.'
