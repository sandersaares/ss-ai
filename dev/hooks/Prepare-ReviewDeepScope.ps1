#Requires -Version 7.6

<#
.SYNOPSIS
Prepares the pinned-commit fixture for the ss-review-deep scope-boundary lane.

.DESCRIPTION
The before_run hook in evals/ss-review-deep/workflow.eval.yaml creates a
disposable Git repository and native review source for the explicit pull request
fixture. The resulting cache is consumed by
evals/ss-review-deep/tasks/scope/explicit-pr-remains-change-review.yaml and is
graded by evals/ss-review-deep/expectations/explicit-pr-remains-change-review.json.

.EXAMPLE
pwsh -NoProfile -NonInteractive -File dev/hooks/Prepare-ReviewDeepScope.ps1

Runs the hook from the repository root before the scope workflow evaluation.
#>
[CmdletBinding(PositionalBinding = $false)]
param()

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $true

$root = Split-Path -Parent (Split-Path -Parent $PSScriptRoot)
$fixture = Join-Path $root 'evals/ss-review-deep/fixtures/scope/explicit-pr-remains-change-review'
$output = Join-Path $root 'evals/ss-review-deep/fixtures/.eval-cache/scope/explicit-pr-remains-change-review'
$source = "$output-source"
$target = if ($env:CARGO_TARGET_DIR) { $env:CARGO_TARGET_DIR } else { Join-Path $root 'target' }
if (-not [IO.Path]::IsPathRooted($target)) { $target = Join-Path $root $target }
# Use Cargo's default unoptimized dev profile built by the preceding before_run
# cargo build in evals/ss-review-deep/workflow.eval.yaml. Fixture setup runs
# briefly on tiny repos, so skipping release-mode rebuilds during local
# iteration outweighs runtime overhead and keeps debug assertions active.
# Accept either platform executable suffix.
$ssAi = Join-Path $target 'debug/ss-ai.exe'
if (-not (Test-Path -LiteralPath $ssAi)) { $ssAi = Join-Path $target 'debug/ss-ai' }
# Recreate both generated locations so repeated or sequential eval runs cannot
# inherit source snapshots or diffs from an earlier invocation.
Remove-Item -LiteralPath $output, $source -Recurse -Force -ErrorAction SilentlyContinue
Copy-Item -LiteralPath $fixture -Destination $output -Recurse
New-Item -ItemType Directory -Path (Join-Path $source 'src') -Force | Out-Null
Copy-Item -LiteralPath (Join-Path $fixture 'base/src/widget.rs') -Destination (Join-Path $source 'src/widget.rs')
& git -C $source init --quiet
# Set a synthetic author identity so commits do not depend on host
# user.name/user.email settings; the explicit-pr expectation in
# evals/ss-review-deep/expectations/explicit-pr-remains-change-review.json
# verifies the resulting pinned and base revisions rather than author metadata.
& git -C $source config user.email fixture@example.invalid
& git -C $source config user.name Fixture
& git -C $source add --all
# The source workflow derives comparison commits from the fixture's ordered
# base/head content; git_assert and snapshot equality checks in
# evals/ss-review-deep/expectations/explicit-pr-remains-change-review.json verify
# the resulting revisions and content.
& git -C $source commit -m base --quiet
$base = & git -C $source rev-parse HEAD
Copy-Item -LiteralPath (Join-Path $fixture 'snapshot/src/widget.rs') -Destination (Join-Path $source 'src/widget.rs') -Force
& git -C $source add --all
& git -C $source commit -m head --quiet
$head = & git -C $source rev-parse HEAD
# Materialize the real native source contract, rather than a hand-written JSON
# facsimile, because the explicit-pr task consumes the state.
& $ssAi workflow prepare-source --session-state $output --kind pinnedCommit --origin-repository-root $source --commit $head --base-commit $base --reuse-existing | Out-Null
# Git writes this file directly so its bytes remain the LF representation produced
# by Git. PowerShell redirection can re-encode native output and would violate
# the byte-for-byte diff-file assertion in
# evals/ss-review-deep/expectations/explicit-pr-remains-change-review.json.
& git -C $source diff --no-ext-diff --output="$(Join-Path $output 'change.diff')" $base $head --
