#Requires -Version 7.6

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
$ssAi = Join-Path $target 'debug/ss-ai.exe'
if (-not (Test-Path -LiteralPath $ssAi)) { $ssAi = Join-Path $target 'debug/ss-ai' }
Remove-Item -LiteralPath $output, $source -Recurse -Force -ErrorAction SilentlyContinue
Copy-Item -LiteralPath $fixture -Destination $output -Recurse
New-Item -ItemType Directory -Path (Join-Path $source 'src') -Force | Out-Null
Copy-Item -LiteralPath (Join-Path $fixture 'base/src/widget.rs') -Destination (Join-Path $source 'src/widget.rs')
& git -C $source init --quiet
& git -C $source config user.email fixture@example.invalid
& git -C $source config user.name Fixture
& git -C $source add --all
& git -C $source commit -m base --quiet
$base = & git -C $source rev-parse HEAD
Copy-Item -LiteralPath (Join-Path $fixture 'snapshot/src/widget.rs') -Destination (Join-Path $source 'src/widget.rs') -Force
& git -C $source add --all
& git -C $source commit -m head --quiet
$head = & git -C $source rev-parse HEAD
& $ssAi workflow prepare-source --session-state $output --kind pinnedCommit --origin-repository-root $source --commit $head --base-commit $base --reuse-existing | Out-Null
& git -C $source diff --no-ext-diff $base $head -- | Set-Content -LiteralPath (Join-Path $output 'change.diff')
