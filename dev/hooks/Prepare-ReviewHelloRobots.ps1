#Requires -Version 7.6

<#
.SYNOPSIS
Stages all isolated inputs used by the hello-robots self-review evaluation.

.DESCRIPTION
The heavy lane's before_run hook recreates its cache, instruction fixture, and
private skill copy below evals/ss-review/fixtures/.eval-cache/hello-robots.
Recreating one owned root prevents state from an earlier Waza run from affecting
the next run. The expectation in
evals/ss-review/expectations/hello-robots-preflight.json verifies the staged
inputs before the task starts.

.EXAMPLE
just eval evals/ss-review/heavy.eval.yaml

Runs the heavy lane through the same generic recipe used by every non-trigger
evaluation.
#>
[CmdletBinding(PositionalBinding = $false)]
param()

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $true

$root = Split-Path -Parent (Split-Path -Parent $PSScriptRoot)
$staging = Join-Path $root 'evals/ss-review/fixtures/.eval-cache/hello-robots'
$cache = Join-Path $staging 'cache'
$instructions = Join-Path $staging 'instructions'
$skillCopy = Join-Path $staging 'skills/ss-review'

# This evaluation owns the complete root. Removing it first makes each run a
# clean replay rather than allowing a cache hit or stale recipe from masking a
# fixture or template regression.
Remove-Item -LiteralPath $staging -Recurse -Force -ErrorAction SilentlyContinue
foreach ($directory in @($cache, $instructions, (Split-Path -Parent $skillCopy))) {
    [void] [IO.Directory]::CreateDirectory($directory)
}
Copy-Item -LiteralPath (Join-Path $root 'skills/ss-review') -Destination $skillCopy -Recurse
Copy-Item -LiteralPath (
    Join-Path $root 'evals/ss-review/fixtures/e2e/hello-robots/instructions/sample-text.instructions.md'
) -Destination (Join-Path $instructions 'sample-text.instructions.md')
# The empty fixture suppresses repository focus areas for the synthetic lane,
# as required by evals/ss-review/expectations/hello-robots-preflight.json.
Copy-Item -LiteralPath (
    Join-Path $root 'evals/ss-review/fixtures/e2e/hello-robots/empty-focus-areas.md'
) -Destination (Join-Path $skillCopy 'focus-areas.md') -Force
$recipe = Join-Path $skillCopy 'pwsh-calls/prepare-focus-areas.md'
$content = Get-Content -LiteralPath $recipe -Raw
$cacheArgumentAnchor = '--cache-directory "{{CACHE_DIRECTORY}}"'
$cacheTableAnchor = '| `CACHE_DIRECTORY` | External focus-area cache root. |'
$snapshotAnchor = 'ss-ai workflow snapshot-instructions --session-state "{{SESSION_STATE}}" --skill-root "{{SKILL_ROOT}}" [--repository-root "{{SOURCE_ROOT}}"] [--repository-instruction "{{REPOSITORY_INSTRUCTION_PATH}}"] [--user-instructions-only]'
foreach ($anchor in @($cacheArgumentAnchor, $cacheTableAnchor, $snapshotAnchor)) {
    # Exact anchors deliberately fail loudly when the authoritative recipe
    # changes, so a future template edit cannot silently disable isolation.
    if (($content.Length - $content.Replace($anchor, '').Length) -ne $anchor.Length) {
        throw "Expected exactly one recipe anchor: $anchor"
    }
}

# packages/ss-ai/src/workflow.rs is the only consumer of
# COPILOT_CUSTOM_INSTRUCTIONS_DIRS in snapshot-instructions. Binding the copied
# recipe directly isolates the instruction snapshot without a host environment
# requirement or a spec-specific justfile recipe.
$escapedInstructions = $instructions.Replace("'", "''")
$instructionBinding = "`$env:COPILOT_CUSTOM_INSTRUCTIONS_DIRS = '$escapedInstructions'"
$content = $content.Replace($snapshotAnchor, "$instructionBinding`n$snapshotAnchor")
# Rewriting only the staged copy preserves the installed skill source.
$escapedCache = $cache.Replace("'", "''")
$content = $content.Replace($cacheArgumentAnchor, "--cache-directory '$escapedCache'")
$content = $content.Replace(
    $cacheTableAnchor,
    "| ``CACHE_DIRECTORY`` | Isolated cache path pre-bound to ``$cache``. |"
)
Set-Content -LiteralPath $recipe -Value $content
