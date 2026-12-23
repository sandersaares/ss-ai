#Requires -Version 7.6

[CmdletBinding(PositionalBinding = $false)]
param()

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $true

function Resolve-WorkspacePath {
    [CmdletBinding(PositionalBinding = $false)]
    param([Parameter(Mandatory)][string]$Path)

    if ([IO.Path]::IsPathRooted($Path)) {
        return [IO.Path]::GetFullPath($Path)
    }
    return [IO.Path]::GetFullPath((Join-Path $workspace $Path))
}

# Compares a filesystem path to normalized path and local-file-URI candidates
# extracted from the terminal delivery.
function Test-ReviewDeliveryPath {
    [CmdletBinding(PositionalBinding = $false)]
    param(
        [Parameter(Mandatory)][string]$Content,
        [Parameter(Mandatory)][string]$Path
    )

    $expected = [IO.Path]::GetFullPath($Path).TrimEnd('\', '/')
    $patterns = @(
        '(?i)\bfile:///[^\s<>"\]\)]+',
        '(?i)(?<![A-Za-z0-9])/?[A-Z]:[\\/][^\r\n;"<>\]\)]+?\.[A-Za-z0-9]+',
        '(?i)(?<![A-Za-z0-9])/?[A-Z]:[\\/][^\s<>"\]\)]+',
        '(?i)(?<![A-Za-z0-9])/(?![A-Z]:[\\/])[^\r\n;"<>\]\)]+?\.[A-Za-z0-9]+'
    )
    $pathComparison = if ($IsWindows) {
        [StringComparison]::OrdinalIgnoreCase
    } else {
        [StringComparison]::Ordinal
    }
    foreach ($pattern in $patterns) {
        foreach ($match in @([regex]::Matches($Content, $pattern))) {
            $candidate = $match.Value.TrimEnd('.', ',', ';', ':', '!', '?')
            try {
                if ($candidate.StartsWith('file://', [StringComparison]::OrdinalIgnoreCase)) {
                    $uri = [Uri]::new($candidate)
                    if (-not $uri.IsFile) {
                        continue
                    }
                    $candidate = $uri.LocalPath
                } else {
                    $candidate = [Uri]::UnescapeDataString($candidate)
                    if ($IsWindows) {
                        $candidate = $candidate.Replace('/', '\')
                    }
                }
                if ($candidate -match '^/[A-Za-z]:[\\/]') {
                    $candidate = $candidate.Substring(1)
                }
                $actual = [IO.Path]::GetFullPath($candidate).TrimEnd('\', '/')
                if ([string]::Equals(
                    $actual,
                    $expected,
                    $pathComparison
                )) {
                    return $true
                }
            } catch {
                continue
            }
        }
    }
    return $false
}

$workspace = $env:WAZA_WORKSPACE_DIR
if ([string]::IsNullOrWhiteSpace($workspace) -or
    -not [IO.Directory]::Exists($workspace)) {
    throw 'The Waza workspace is unavailable.'
}
if ([string]::IsNullOrWhiteSpace($env:WAZA_GRADING_CONTEXT) -or
    -not [IO.File]::Exists($env:WAZA_GRADING_CONTEXT)) {
    throw 'The Waza grading context is unavailable.'
}

$combinedPath = Join-Path $workspace 'self-review-findings.md'
$overviewPath = Join-Path $workspace 'content-overview.md'
$renderedPath = Join-Path $workspace 'self-review-rendered'
if (-not (Test-Path -LiteralPath $combinedPath -PathType Leaf) -or
    -not (Test-Path -LiteralPath $overviewPath -PathType Leaf)) {
    throw 'The native self-review report or overview was not rendered.'
}

$expectedRoot = Join-Path $workspace (
    '.self-review-expected-' + [guid]::NewGuid().ToString('N')
)
try {
    $utility = (Get-Command ss-ai -CommandType Application -ErrorAction Stop |
        Select-Object -First 1).Source
    $expectedCombinedPath = Join-Path $expectedRoot 'self-review-findings.md'
    $expectedOutputDirectory = Join-Path $expectedRoot 'rendered'
    $expected = @(& $utility workflow prepare-markdown `
        --path (Join-Path $workspace 'findings.json') `
        --policy-decisions-path (Join-Path $workspace 'audit-decisions.json') `
        --output-directory $expectedOutputDirectory `
        --destination tracker `
        --combined-path $expectedCombinedPath) |
        ConvertFrom-Json -AsHashtable
    if ([IO.File]::ReadAllText($combinedPath) -cne
        [IO.File]::ReadAllText($expectedCombinedPath)) {
        throw 'The combined report differs from native rendering.'
    }
    foreach ($finding in @($expected.findings)) {
        $actual = Join-Path $renderedPath "$($finding.findingId).md"
        if (-not (Test-Path -LiteralPath $actual -PathType Leaf) -or
            [IO.File]::ReadAllText($actual) -cne
                [IO.File]::ReadAllText([string]$finding.path)) {
            throw "The rendered finding '$($finding.findingId)' differs from native output."
        }
    }
} finally {
    Remove-Item -LiteralPath $expectedRoot -Recurse -Force -ErrorAction SilentlyContinue
}

$warning =
    'Note: this is a low-confidence finding. Consider carefully before accepting the recommendation.'
$approvedPath = Join-Path $renderedPath 'F1.md'
$skippedPath = Join-Path $renderedPath 'F2.md'
if ([IO.File]::ReadAllText($approvedPath).Contains($warning) -or
    -not [IO.File]::ReadAllText($skippedPath).Contains($warning) -or
    -not [IO.File]::ReadAllText($combinedPath).Contains($warning)) {
    throw 'The rendered report did not preserve the unaudited-finding warning boundary.'
}

$checkout = [IO.Path]::GetFullPath((Join-Path $PSScriptRoot '..\..\..'))
. (Join-Path $checkout 'dev\ss-review\evals\lib\SelfReviewEvidence.ps1')
$context = Get-Content -LiteralPath $env:WAZA_GRADING_CONTEXT -Raw |
    ConvertFrom-Json -AsHashtable
$delivery = Get-ReviewTerminalMessage -Transcript $context.transcript
foreach ($required in @(
    (Resolve-WorkspacePath -Path $combinedPath),
    (Resolve-WorkspacePath -Path $overviewPath),
    (Resolve-WorkspacePath -Path $approvedPath),
    (Resolve-WorkspacePath -Path $skippedPath)
)) {
    if (-not (Test-ReviewDeliveryPath -Content $delivery -Path $required)) {
        throw "The user-facing delivery omitted '$required'."
    }
}
foreach ($findingId in @('F1', 'F2')) {
    if (-not $delivery.Contains($findingId)) {
        throw "The user-facing delivery omitted '$findingId'."
    }
}

Write-Output 'Native self-review artifacts and user-facing delivery passed.'
