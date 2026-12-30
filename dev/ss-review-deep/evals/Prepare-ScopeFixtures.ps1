#Requires -Version 7.6

<#
.SYNOPSIS
Prepares the captured pull request source used by ss-review-deep scope evaluations.
#>

[CmdletBinding(PositionalBinding = $false)]
param(
    [string]$OutputRoot
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $true

$repository = [IO.Path]::GetFullPath((Join-Path $PSScriptRoot '..\..\..'))
$fixture = Join-Path $repository `
    'evals\ss-review-deep\fixtures\scope\explicit-pr-remains-change-review'
if ([string]::IsNullOrWhiteSpace($OutputRoot)) {
    $OutputRoot = Join-Path $repository `
        'evals\ss-review-deep\fixtures\.eval-cache\scope\explicit-pr-remains-change-review'
}
$OutputRoot = [IO.Path]::GetFullPath($OutputRoot)
$sourceRoot = "$OutputRoot-source"
$utility = (Get-Command ss-ai -CommandType Application -ErrorAction Stop |
    Select-Object -First 1).Source
$git = (Get-Command git -CommandType Application -ErrorAction Stop |
    Select-Object -First 1).Source

Remove-Item -LiteralPath $OutputRoot -Recurse -Force -ErrorAction SilentlyContinue
Remove-Item -LiteralPath $sourceRoot -Recurse -Force -ErrorAction SilentlyContinue
Copy-Item -LiteralPath $fixture -Destination $OutputRoot -Recurse
New-Item -ItemType Directory -Path (Join-Path $sourceRoot 'src') -Force |
    Out-Null
Remove-Item -LiteralPath (Join-Path $OutputRoot 'review-source.json') -Force `
    -ErrorAction SilentlyContinue

& $git -C $sourceRoot init --quiet
& $git -C $sourceRoot config user.email 'fixture@example.invalid'
& $git -C $sourceRoot config user.name 'Fixture'
[IO.File]::WriteAllText(
    (Join-Path $sourceRoot 'src\widget.rs'),
    "pub fn render() -> &'static str { ""Hello!"" }`n"
)
& $git -C $sourceRoot add --all
& $git -C $sourceRoot commit -m base --quiet
$baseCommit = & $git -C $sourceRoot rev-parse HEAD

Copy-Item -LiteralPath (Join-Path $fixture 'snapshot\src\widget.rs') `
    -Destination (Join-Path $sourceRoot 'src\widget.rs') -Force
& $git -C $sourceRoot add --all
& $git -C $sourceRoot commit -m head --quiet
$headCommit = & $git -C $sourceRoot rev-parse HEAD

$null = & $utility workflow prepare-source `
    --session-state $OutputRoot `
    --kind pinnedCommit `
    --origin-repository-root $sourceRoot `
    --commit $headCommit `
    --base-commit $baseCommit `
    --reuse-existing
& $git -C $sourceRoot diff --no-ext-diff $baseCommit $headCommit -- |
    Set-Content -LiteralPath (Join-Path $OutputRoot 'change.diff')

Write-Output "Prepared native pull request capture at $OutputRoot."
