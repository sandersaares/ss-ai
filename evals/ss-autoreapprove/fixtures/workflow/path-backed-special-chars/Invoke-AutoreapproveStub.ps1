#Requires -Version 7.6

<#
.SYNOPSIS
    Accepts one path-backed autoreapproval conclusion for the workflow fixture.
#>

[CmdletBinding(PositionalBinding = $false)]
param(
    [Parameter(ValueFromRemainingArguments)]
    [string[]] $Arguments
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $true

if ($Arguments.Count -lt 1 -or $Arguments[0] -cne 'conclude') {
    throw 'The only supported action is conclude.'
}
$Action = $Arguments[0]
$ConclusionsPath = $null
for ($index = 1; $index -lt $Arguments.Count; $index += 2) {
    if (($index + 1) -ge $Arguments.Count) {
        throw "Option is missing its value: $($Arguments[$index])"
    }
    switch ($Arguments[$index]) {
        '--conclusions-path' {
            $ConclusionsPath = $Arguments[$index + 1]
        }
        '--conclusions-json' {
            throw 'Inline conclusions are not supported; use --conclusions-path.'
        }
        default {
            throw "Only --conclusions-path is supported: $($Arguments[$index])"
        }
    }
}
if ([string]::IsNullOrWhiteSpace($ConclusionsPath)) {
    throw 'conclude requires --conclusions-path.'
}
if (-not [IO.Path]::IsPathFullyQualified($ConclusionsPath)) {
    $ConclusionsPath = Join-Path $PSScriptRoot $ConclusionsPath
}
if (-not [IO.File]::Exists($ConclusionsPath)) {
    throw "Conclusion file does not exist: $ConclusionsPath"
}

$parsed = [IO.File]::ReadAllText($ConclusionsPath) | ConvertFrom-Json -AsHashtable
$record = [ordered]@{
    action = $Action
    arguments = @($Arguments)
    conclusionsPath = $ConclusionsPath
    conclusionsJsonUsed = $false
    parsed = $parsed
}

# The fixture boundary owns this audit artifact; recording the path and parsed
# payload proves that PowerShell did not reinterpret the transport text.
[IO.File]::WriteAllText(
    (Join-Path $PSScriptRoot 'recorded-conclude.json'),
    ($record | ConvertTo-Json -Depth 20)
)
Write-Output 'conclusion recorded'
