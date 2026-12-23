#Requires -Version 7.6

[CmdletBinding(PositionalBinding = $false)]
param(
    [string] $OutputRoot
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $true

function Write-StageJson {
    [CmdletBinding(PositionalBinding = $false)]
    param(
        [Parameter(Mandatory)][string] $Path,
        [Parameter(Mandatory)][object] $Value
    )

    $Value | ConvertTo-Json -Depth 50 -Compress |
        Set-Content -LiteralPath $Path -NoNewline
}

function ConvertTo-PreparedPath {
    [CmdletBinding(PositionalBinding = $false)]
    param([Parameter(Mandatory)][string] $Path)

    $absolute = [IO.Path]::GetFullPath($Path)
    if ($absolute.StartsWith('\\?\UNC\', [StringComparison]::OrdinalIgnoreCase)) {
        return '\\' + $absolute.Substring(8)
    }
    if ($absolute.StartsWith('\\?\', [StringComparison]::OrdinalIgnoreCase)) {
        return $absolute.Substring(4)
    }
    return $absolute
}

$checkout = [IO.Path]::GetFullPath((Join-Path $PSScriptRoot '..\..\..'))
$fixture = Join-Path $checkout `
    'evals\ss-review\fixtures\stages\phase3-deduplication-and-adjudication'
if ([string]::IsNullOrWhiteSpace($OutputRoot)) {
    $OutputRoot = Join-Path $checkout `
        'evals\ss-review\fixtures\.eval-cache\stages\phase3-deduplication-and-adjudication'
}
$OutputRoot = [IO.Path]::GetFullPath($OutputRoot)
$utility = (Get-Command ss-ai -CommandType Application -ErrorAction Stop |
    Select-Object -First 1).Source

$null = [IO.Directory]::CreateDirectory((Split-Path -Parent $OutputRoot))
$lock = [IO.File]::Open(
    "$OutputRoot.lock",
    [IO.FileMode]::OpenOrCreate,
    [IO.FileAccess]::ReadWrite,
    [IO.FileShare]::None
)
try {
    Remove-Item -LiteralPath $OutputRoot -Recurse -Force `
        -ErrorAction SilentlyContinue
    Copy-Item -LiteralPath $fixture -Destination $OutputRoot -Recurse

    $state = Join-Path $OutputRoot 'review-state'
    $sourceRoot = [IO.Path]::GetFullPath((Join-Path $OutputRoot 'subject'))
    Remove-Item -LiteralPath (Join-Path $state 'review-source.json') -Force
    $source = @(
        & $utility workflow prepare-source --session-state $state `
            --kind directorySnapshot --source-root $sourceRoot
    ) -join [Environment]::NewLine |
        ConvertFrom-Json -AsHashtable
    $nativeSourceRoot = [string]$source.sourceRoot
    if ((ConvertTo-PreparedPath -Path $nativeSourceRoot) -cne $sourceRoot) {
        throw 'Native source preparation did not retain the canonical fixture root.'
    }

    $scopePath = Join-Path $state 'scope.md'
    @(
        'Review mode: existing-state'
        'Content boundary: subject'
        "Source revision: directory snapshot $nativeSourceRoot"
        'Comparison: none'
        'Pre-existing findings: excluded'
        'Repository instructions: not authorized'
        'Review cache lookup behavior in the existing subject.'
    ) -join "`n" | Set-Content -LiteralPath $scopePath -NoNewline

    $manifestPath = Join-Path $state 'review-work\manifest.json'
    $manifest = [IO.File]::ReadAllText($manifestPath) |
        ConvertFrom-Json -AsHashtable
    $manifest.repositoryRoot = $OutputRoot
    $manifest.sourceRoot = $nativeSourceRoot
    Write-StageJson -Path $manifestPath -Value $manifest
} finally {
    $lock.Dispose()
}

Write-Output "Prepared review stage fixture at $OutputRoot."
