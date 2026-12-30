#Requires -Version 7.6

[CmdletBinding(PositionalBinding = $false)]
param()

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $true

$root = Split-Path -Parent (Split-Path -Parent $PSScriptRoot)
if (-not [IO.Path]::IsPathRooted($env:SS_REVIEW_E2E_CHECKOUT)) { throw 'SS_REVIEW_E2E_CHECKOUT must be absolute.' }
if (-not [IO.Path]::IsPathRooted($env:SS_REVIEW_HELLO_ROBOTS_CACHE_DIR)) { throw 'SS_REVIEW_HELLO_ROBOTS_CACHE_DIR must be absolute.' }
$checkout = [IO.Path]::GetFullPath($env:SS_REVIEW_E2E_CHECKOUT)
$cache = [IO.Path]::GetFullPath($env:SS_REVIEW_HELLO_ROBOTS_CACHE_DIR)
if ($checkout -ne [IO.Path]::GetFullPath($root)) { throw 'SS_REVIEW_E2E_CHECKOUT must name this checkout.' }
if (-not $cache.StartsWith([IO.Path]::GetFullPath([IO.Path]::GetTempPath()), [StringComparison]::OrdinalIgnoreCase) -or
    $cache.StartsWith([IO.Path]::GetFullPath($root), [StringComparison]::OrdinalIgnoreCase)) {
    throw 'SS_REVIEW_HELLO_ROBOTS_CACHE_DIR must be under the temporary directory.'
}

$output = Join-Path $root 'evals/ss-review/fixtures/.eval-cache/hello-robots/skills/ss-review'
Remove-Item -LiteralPath $output -Recurse -Force -ErrorAction SilentlyContinue
Copy-Item -LiteralPath (Join-Path $root 'skills/ss-review') -Destination $output -Recurse
Copy-Item -LiteralPath (Join-Path $root 'evals/ss-review/fixtures/e2e/hello-robots/empty-focus-areas.md') -Destination (Join-Path $output 'focus-areas.md') -Force
$recipe = Join-Path $output 'pwsh-calls/prepare-focus-areas.md'
$content = Get-Content -LiteralPath $recipe -Raw
$content = $content.Replace('--cache-directory "{{CACHE_DIRECTORY}}"', "--cache-directory `"$cache`"")
$content = $content.Replace('| `CACHE_DIRECTORY` | External focus-area cache root. |', "| ``CACHE_DIRECTORY`` | Isolated cache path pre-bound to ``$cache``. |")
Set-Content -LiteralPath $recipe -Value $content
