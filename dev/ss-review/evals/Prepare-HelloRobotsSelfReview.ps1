#Requires -Version 7.6

<#
.SYNOPSIS
Stages an isolated ss-review skill root for the hello-robots evaluation.

.DESCRIPTION
Tracked checkout files remain unchanged. The staged skill copy retains the
ordinary workflow and replaces focus-areas.md with an evaluator-owned
placeholder so the synthetic user instruction is the only review criterion.
#>
[CmdletBinding(PositionalBinding = $false)]
param()

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $true

$checkout = [IO.Path]::GetFullPath((Join-Path $PSScriptRoot '..\..\..'))
. (Join-Path $checkout 'dev\ss-review\evals\lib\SelfReviewEvidence.ps1')
if (-not $env:SS_REVIEW_E2E_CHECKOUT -or
    -not [IO.Path]::IsPathFullyQualified($env:SS_REVIEW_E2E_CHECKOUT) -or
    -not (Test-ReviewPathIdentity $checkout $env:SS_REVIEW_E2E_CHECKOUT) -or
    -not (Test-ReviewPathIdentity $checkout (Get-Location).ProviderPath)) {
    throw 'Set SS_REVIEW_E2E_CHECKOUT to this active checkout and run from the checkout root.'
}
if (-not $env:SS_REVIEW_HELLO_ROBOTS_CACHE_DIR -or
    -not [IO.Path]::IsPathFullyQualified($env:SS_REVIEW_HELLO_ROBOTS_CACHE_DIR)) {
    throw 'Set SS_REVIEW_HELLO_ROBOTS_CACHE_DIR to the isolated cache directory.'
}

$cacheRoot = Join-Path $checkout 'evals\ss-review\fixtures\.eval-cache\hello-robots'
$destination = [IO.Path]::GetFullPath((Join-Path $cacheRoot 'skills\ss-review'))
$cacheDirectory = [IO.Path]::GetFullPath($env:SS_REVIEW_HELLO_ROBOTS_CACHE_DIR)
$temporaryRoot = [IO.Path]::GetFullPath([IO.Path]::GetTempPath())
if (-not (Test-ReviewPathWithin -Path $cacheDirectory -Root $temporaryRoot) -or
    (Test-ReviewPathIdentity $cacheDirectory $temporaryRoot)) {
    throw 'The hello-robots cache must be a private directory under the OS temp root.'
}
if (Test-ReviewPathWithin -Path $cacheDirectory -Root $checkout) {
    throw 'The hello-robots cache must not be inside the checkout.'
}

$source = Join-Path $checkout 'skills\ss-review'
$criterion = Join-Path $checkout 'evals\ss-review\fixtures\e2e\hello-robots\empty-focus-areas.md'
$parent = [IO.Directory]::CreateDirectory((Split-Path -Parent $destination)).FullName
$staging = Join-Path $parent ((Split-Path -Leaf $destination) + '.staging-' + [guid]::NewGuid().ToString('N'))
$null = [IO.Directory]::CreateDirectory($cacheRoot)
$lock = [IO.File]::Open(
    (Join-Path $cacheRoot 'hello-robots.lock'),
    [IO.FileMode]::OpenOrCreate,
    [IO.FileAccess]::ReadWrite,
    [IO.FileShare]::None
)
try {
    [void] [IO.Directory]::CreateDirectory($staging)
    foreach ($entry in Get-ChildItem -Force -LiteralPath $source) {
        Copy-Item -LiteralPath $entry.FullName -Destination $staging -Recurse -Force
    }
    Copy-Item -LiteralPath $criterion -Destination (Join-Path $staging 'focus-areas.md') -Force
    $recipePath = Join-Path $staging 'pwsh-calls\prepare-focus-areas.md'
    if (-not [IO.File]::Exists($recipePath)) {
        throw 'The staged focus-area recipe is missing.'
    }
    $recipe = [IO.File]::ReadAllText($recipePath)
    $cacheArgument = '--cache-directory "{{CACHE_DIRECTORY}}"'
    if (-not $recipe.Contains($cacheArgument, [StringComparison]::Ordinal)) {
        throw 'The staged focus-area recipe does not contain the cache placeholder argument.'
    }
    $recipe = $recipe.Replace(
        $cacheArgument,
        '--cache-directory "' + $cacheDirectory + '"'
    )
    $cacheRow = '| `CACHE_DIRECTORY` | External focus-area cache root. |'
    if (-not $recipe.Contains($cacheRow, [StringComparison]::Ordinal)) {
        throw 'The staged focus-area recipe does not contain the cache placeholder description.'
    }
    $recipe = $recipe.Replace(
        $cacheRow,
        '| `CACHE_DIRECTORY` | Isolated cache path pre-bound to `' + $cacheDirectory + '`. |'
    )
    [IO.File]::WriteAllText($recipePath, $recipe)
    Remove-Item -LiteralPath $destination -Recurse -Force -ErrorAction SilentlyContinue
    [IO.Directory]::Move($staging, $destination)
} finally {
    if (Test-Path -LiteralPath $staging) {
        Remove-Item -LiteralPath $staging -Recurse -Force
    }
    $lock.Dispose()
}

Write-Output "Staged hello-robots ss-review at $destination."
