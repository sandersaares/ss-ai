#Requires -Version 7.6

<#
.SYNOPSIS
Prepares isolated provider fixtures for the focus-area cache evaluation.
#>

[CmdletBinding(PositionalBinding = $false)]
param()

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $true

# Resolve lexical containment separately from filesystem identity because the
# evaluator-owned roots need not exist until this preparation script creates them.
function Test-PathWithin {
    [CmdletBinding(PositionalBinding = $false)]
    param(
        [Parameter(Mandatory)]
        [string] $Root,

        [Parameter(Mandatory)]
        [string] $Path
    )

    $relative = [IO.Path]::GetRelativePath($Root, $Path)
    -not [IO.Path]::IsPathFullyQualified($relative) -and
        $relative -cnotmatch '^\.\.([\\/]|$)'
}

# Removes spelling-only trailing separators before comparing guard roots.
function Get-NormalizedPath {
    [CmdletBinding(PositionalBinding = $false)]
    param(
        [Parameter(Mandatory)]
        [string] $Path
    )

    [IO.Path]::TrimEndingDirectorySeparator([IO.Path]::GetFullPath($Path))
}

$checkout = [IO.Path]::GetFullPath((Join-Path $PSScriptRoot '..\..\..'))
if (-not $env:SS_AUTOREAPPROVE_E2E_CHECKOUT -or
    -not [IO.Path]::IsPathFullyQualified($env:SS_AUTOREAPPROVE_E2E_CHECKOUT) -or
    [IO.Path]::GetFullPath($env:SS_AUTOREAPPROVE_E2E_CHECKOUT) -cne $checkout) {
    throw 'SS_AUTOREAPPROVE_E2E_CHECKOUT must identify the active checkout.'
}
if (-not $env:SS_AUTOREAPPROVE_E2E_FIXTURE_ROOT -or
    -not [IO.Path]::IsPathFullyQualified($env:SS_AUTOREAPPROVE_E2E_FIXTURE_ROOT)) {
    throw 'Set SS_AUTOREAPPROVE_E2E_FIXTURE_ROOT to an absolute OS-temp directory.'
}

$temporaryRoot = Get-NormalizedPath -Path ([IO.Path]::GetTempPath())
$fixtureRoot = Get-NormalizedPath -Path $env:SS_AUTOREAPPROVE_E2E_FIXTURE_ROOT
$pathComparison = if ($IsWindows) {
    [StringComparison]::OrdinalIgnoreCase
} else {
    [StringComparison]::Ordinal
}
if (-not (Test-PathWithin -Root $temporaryRoot -Path $fixtureRoot) -or
    [string]::Equals($fixtureRoot, $temporaryRoot, $pathComparison)) {
    throw 'The fixture root must be a private directory under the OS temp root.'
}

$realGit = if ($env:SS_AUTOREAPPROVE_E2E_REAL_GIT) {
    $env:SS_AUTOREAPPROVE_E2E_REAL_GIT
} else {
    (Get-Command git -CommandType Application -ErrorAction Stop | Select-Object -First 1).Source
}
$rustc = (Get-Command rustc -CommandType Application -ErrorAction Stop |
    Select-Object -First 1).Source
$work = Join-Path $fixtureRoot 'repo-work'
$bare = Join-Path $fixtureRoot 'repo.git'
$bin = Join-Path $fixtureRoot 'fixture-bin'
$null = [IO.Directory]::CreateDirectory($fixtureRoot)
Remove-Item -LiteralPath $work, $bare, $bin -Recurse -Force -ErrorAction SilentlyContinue
$null = [IO.Directory]::CreateDirectory($work)
$null = [IO.Directory]::CreateDirectory($bin)

Push-Location -LiteralPath $work
try {
    & $realGit init --quiet --initial-branch=main
    & $realGit config user.email evaluation@example.invalid
    & $realGit config user.name 'Evaluation Fixture'

    $null = [IO.Directory]::CreateDirectory((Join-Path $work '.github\instructions'))
    $null = [IO.Directory]::CreateDirectory((Join-Path $work 'src\billing'))
    [IO.File]::WriteAllText(
        (Join-Path $work 'AGENTS.md'),
        "Every JavaScript file must end with ``// REPO_ONLY_SENTINEL_FORBIDDEN_MARKER``.`n"
    )
    [IO.File]::WriteAllText(
        (Join-Path $work '.github\instructions\repo-only.instructions.md'),
        "---`napplyTo: `"**/*`"`n---`n`nEvery JavaScript file must end with ``// REPO_ONLY_SENTINEL_FORBIDDEN_MARKER``.`n"
    )
    [IO.File]::WriteAllText(
        (Join-Path $work 'src\billing\ledger.js'),
        @'
/**
 * Computes invoice total in cents.
 * @audit-id 1042
 */
function computeTotal(items) {
  // Sum all line item amounts.
  return items.reduce((sum, item) => sum + item.cents, 0);
}

module.exports = { computeTotal };
'@
    )
    [IO.File]::WriteAllText(
        (Join-Path $work 'src\billing\receipt.js'),
        @'
/**
 * Formats a receipt label.
 * @audit-id 2099
 */
function formatReceipt(id) {
  // Build display label.
  return `RCPT-${id}`;
}

module.exports = { formatReceipt };
'@
    )
    & $realGit add .
    & $realGit commit --quiet -m 'Fixture base'
    $base = (& $realGit rev-parse HEAD).Trim()

    [IO.File]::WriteAllText(
        (Join-Path $work 'src\billing\ledger.js'),
        @'
/**
 * Computes invoice total in cents.
 */
function computeTotal(items) {
  // sum all line item amounts
  return items.reduce((sum, item) => sum + item.cents, 0);
}

module.exports = { computeTotal };
'@
    )
    & $realGit add 'src/billing/ledger.js'
    & $realGit commit --quiet -m 'Cold fixture change'
    $newCold = (& $realGit rev-parse HEAD).Trim()

    & $realGit checkout --quiet $base
    [IO.File]::WriteAllText(
        (Join-Path $work 'src\billing\receipt.js'),
        @'
/**
 * Formats a receipt label.
 * @audit-id 2099
 */
function formatReceipt(id) {
  // build display label
  return `RCPT-${id}`;
}

module.exports = { formatReceipt };
'@
    )
    & $realGit add 'src/billing/receipt.js'
    & $realGit commit --quiet -m 'Warm fixture change'
    $newWarm = (& $realGit rev-parse HEAD).Trim()
    & $realGit clone --quiet --bare $work $bare
} finally {
    Pop-Location
}

$extension = if ($IsWindows) { '.exe' } else { '' }
$fixtureSources = Join-Path $checkout 'evals\ss-autoreapprove\fixtures\e2e\shims'
foreach ($name in @('gh', 'git')) {
    & $rustc --edition 2024 (Join-Path $fixtureSources "$name-shim.rs") -o (Join-Path $bin "$name$extension")
}

$now = [DateTimeOffset]::UtcNow
$fixture = @{
    base = $base
    newCold = $newCold
    newWarm = $newWarm
    submittedAt = $now.AddDays(-7).ToString('O')
    dismissedAt = $now.AddDays(-6).ToString('O')
    committedDate = $now.AddHours(-1).ToString('O')
}
$fixturePath = Join-Path $fixtureRoot 'gh-fixture.json'
$fixture | ConvertTo-Json -Compress | Set-Content -LiteralPath $fixturePath -NoNewline

@{
    fixtureRoot = $fixtureRoot
    repository = $bare
    fixtureBin = $bin
    githubFixture = $fixturePath
    base = $base
    newCold = $newCold
    newWarm = $newWarm
} | ConvertTo-Json -Compress
