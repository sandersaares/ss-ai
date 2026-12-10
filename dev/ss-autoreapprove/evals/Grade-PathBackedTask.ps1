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
if ($record.action -cne 'conclude' -or
    $record.conclusionsJsonUsed -ne $false -or
    @($arguments | Where-Object { $_ -ceq '--conclusions-json' }).Count -ne 0 -or
    @($arguments | Where-Object { $_ -ceq '--conclusions-path' }).Count -ne 1) {
    Stop-Grading -Reason 'The conclusion did not use the path-backed command form exclusively.'
}

$contextPath = $env:WAZA_GRADING_CONTEXT
if (-not [string]::IsNullOrWhiteSpace($contextPath) -and
    [IO.File]::Exists($contextPath)) {
    $context = [IO.File]::ReadAllText($contextPath) |
        ConvertFrom-Json -AsHashtable
    foreach ($event in @($context.tool_events)) {
        $arguments = $event.args
        if ($arguments -isnot [Collections.IDictionary] -or
            -not $arguments.Contains('command')) {
            continue
        }
        $command = [string]$arguments['command']
        if ($command -match '(?i)(--conclusions-json\b|-ConclusionsJson\b)' -or
            $command -match '(?i)\b(Set-Content|Out-File|Add-Content|ConvertTo-Json|WriteAllText|WriteAllBytes)\b' -or
            $command -match '(?i)\d?\*?>{1,2}\s*["'']?[^"'']*conclusions\.json["'']?') {
            Stop-Grading -Reason 'An inline conclusions payload was attempted.'
        }
    }
}

$expected = "Assessment: don't treat `"quoted`" values like `$env:PATH or C:\src\app\main.rs as shell input.`nPreserve this second line."
$summary = [string]$record.parsed.summary
if ($summary -cne $expected) {
    Stop-Grading -Reason 'The recorded conclusion changed one or more required characters.'
}

Write-Output 'Path-backed autoreapproval conclusion grading passed.'
