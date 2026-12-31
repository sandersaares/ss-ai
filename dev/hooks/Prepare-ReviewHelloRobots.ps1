#Requires -Version 7.6

<#
.SYNOPSIS
Stages the isolated skill copy used by the hello-robots self-review evaluation.

.DESCRIPTION
The dedicated hello-robots lane is launched by the
eval-self-review-hello-robots recipe in justfile. That recipe supplies the
temporary paths, and the before_run hook in
evals/ss-review/hello-robots-self-review.eval.yaml prepares a private skill copy.
evals/ss-review/expectations/hello-robots-preflight.json checks the checkout,
cache, instruction, and generated-recipe isolation before the Waza task starts.

.EXAMPLE
just eval-self-review-hello-robots

Runs the supported recipe that establishes all required environment variables.
#>
[CmdletBinding(PositionalBinding = $false)]
param()

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $true

$root = Split-Path -Parent (Split-Path -Parent $PSScriptRoot)
# The lane intentionally rejects ambient or relative locations: the preflight
# contract in evals/ss-review/expectations/hello-robots-preflight.json proves
# that the checkout variable names the active checkout and that the cache
# variable points outside it but inside the operating-system temporary
# directory. The justfile recipe supplies both variables.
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
# Recreate the cache copy so every run sees the checked-in skill followed by only
# the substitutions owned by this hook.
Remove-Item -LiteralPath $output -Recurse -Force -ErrorAction SilentlyContinue
Copy-Item -LiteralPath (Join-Path $root 'skills/ss-review') -Destination $output -Recurse
# The empty fixture suppresses repository focus areas for the synthetic lane,
# as required by evals/ss-review/expectations/hello-robots-preflight.json.
Copy-Item -LiteralPath (Join-Path $root 'evals/ss-review/fixtures/e2e/hello-robots/empty-focus-areas.md') -Destination (Join-Path $output 'focus-areas.md') -Force
$recipe = Join-Path $output 'pwsh-calls/prepare-focus-areas.md'
$content = Get-Content -LiteralPath $recipe -Raw
# Bind the exact command and table placeholders defined by
# skills/ss-review/pwsh-calls/prepare-focus-areas.md. Rewriting only the copied
# recipe preserves the installed skill source while giving the eval an isolated
# cache root that the preflight can verify.
$content = $content.Replace('--cache-directory "{{CACHE_DIRECTORY}}"', "--cache-directory `"$cache`"")
$content = $content.Replace('| `CACHE_DIRECTORY` | External focus-area cache root. |', "| ``CACHE_DIRECTORY`` | Isolated cache path pre-bound to ``$cache``. |")
Set-Content -LiteralPath $recipe -Value $content
