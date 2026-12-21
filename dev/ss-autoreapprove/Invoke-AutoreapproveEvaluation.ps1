#Requires -Version 7.6

<#
.SYNOPSIS
Runs the opt-in ss-autoreapprove focus-area cache evaluation.

.DESCRIPTION
The runner builds the checkout utility and stages all provider and instruction
overrides in private OS-temp directories. It restores the caller's shim
environment in all cases and removes private build and fixture state unless
KeepWorkspace is specified.
#>

[CmdletBinding(PositionalBinding = $false)]
param(
    [Parameter(Mandatory)]
    [string] $Model,

    [Parameter(Mandatory)]
    [string] $OutputDirectory,

    [switch] $KeepWorkspace,

    [ValidateNotNullOrEmpty()]
    [string[]] $CargoCommand = @('cargo'),

    [ValidateNotNullOrEmpty()]
    [string[]] $WazaCommand = @('waza')
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $true

$checkout = [IO.Path]::GetFullPath((Join-Path $PSScriptRoot '..\..'))
$workflow = Join-Path $checkout 'evals\ss-autoreapprove\focus-area-cache-e2e.eval.yaml'
if (-not (Test-Path -LiteralPath $workflow -PathType Leaf)) {
    throw "Evaluation spec not found: $workflow"
}
if ([string]::IsNullOrWhiteSpace($Model)) {
    throw 'Model must identify an explicitly selected model.'
}

$realGit = (Get-Command git -CommandType Application -ErrorAction Stop |
    Select-Object -First 1).Source
$root = Join-Path ([IO.Path]::GetTempPath()) "ss-autoreapprove-e2e-$([guid]::NewGuid().ToString('N'))"
$target = Join-Path $root 'checkout-build'
$fixtureRoot = Join-Path $root 'fixture'
$null = [IO.Directory]::CreateDirectory($root)

$shimEnvironment = [ordered]@{
    SS_AUTOREAPPROVE_E2E_CHECKOUT = $checkout
    SS_AUTOREAPPROVE_E2E_FIXTURE_ROOT = $fixtureRoot
    SS_AUTOREAPPROVE_E2E_REAL_GIT = $realGit
    SS_AUTOREAPPROVE_E2E_GH_FIXTURE = Join-Path $fixtureRoot 'gh-fixture.json'
    SS_AUTOREAPPROVE_E2E_FIXTURE_REPO = Join-Path $fixtureRoot 'repo.git'
    SS_AUTOREAPPROVE_E2E_FIXTURE_URLS =
        'https://github.com/example/widgets-cold,https://github.com/example/widgets-warm'
}
$previousEnvironment = @{}
foreach ($name in $shimEnvironment.Keys) {
    $previousEnvironment[$name] = [Environment]::GetEnvironmentVariable($name, 'Process')
}

try {
    foreach ($name in $shimEnvironment.Keys) {
        [Environment]::SetEnvironmentVariable($name, [string]$shimEnvironment[$name], 'Process')
    }

    $cargo = $CargoCommand[0]
    if ([IO.Path]::IsPathFullyQualified($cargo) -or $cargo -match '[\\/]') {
        if (-not (Test-Path -LiteralPath $cargo -PathType Leaf)) {
            throw "Cargo executable not found: $cargo"
        }
        $cargo = (Resolve-Path -LiteralPath $cargo).ProviderPath
    } else {
        $cargo = (Get-Command $cargo -CommandType Application -ErrorAction Stop |
            Select-Object -First 1).Source
    }
    $build = [Diagnostics.ProcessStartInfo]::new($cargo)
    $build.UseShellExecute = $false
    $build.WorkingDirectory = $checkout
    $build.Environment['CARGO_TARGET_DIR'] = $target
    foreach ($argument in @(
        @($CargoCommand | Select-Object -Skip 1) +
        @('build', '--locked', '--package', 'ss-ai', '--bin', 'ss-ai')
    )) {
        $build.ArgumentList.Add($argument)
    }
    $buildProcess = [Diagnostics.Process]::Start($build)
    try {
        $buildProcess.WaitForExit()
        if ($buildProcess.ExitCode -ne 0) {
            throw "Building ss-ai failed with exit code $($buildProcess.ExitCode)."
        }
    } finally {
        $buildProcess.Dispose()
    }

    $executable = $WazaCommand[0]
    if ([IO.Path]::IsPathFullyQualified($executable) -or $executable -match '[\\/]') {
        if (-not (Test-Path -LiteralPath $executable -PathType Leaf)) {
            throw "Waza executable not found: $executable"
        }
        $executable = (Resolve-Path -LiteralPath $executable).ProviderPath
    } else {
        $executable = (Get-Command $executable -CommandType Application -ErrorAction Stop |
            Select-Object -First 1).Source
    }

    $start = [Diagnostics.ProcessStartInfo]::new($executable)
    $start.UseShellExecute = $false
    $start.WorkingDirectory = $checkout
    foreach ($name in $shimEnvironment.Keys) {
        $start.Environment[$name] = [string]$shimEnvironment[$name]
    }
    $start.Environment['CARGO_TARGET_DIR'] = $target
    $start.Environment['COPILOT_CUSTOM_INSTRUCTIONS_DIRS'] =
        Join-Path $checkout 'evals\ss-autoreapprove\fixtures\e2e\user-instructions'
    $start.Environment['PATH'] =
        (Join-Path $fixtureRoot 'fixture-bin') + [IO.Path]::PathSeparator +
        (Join-Path $target 'debug') + [IO.Path]::PathSeparator + $env:PATH

    foreach ($argument in @($WazaCommand | Select-Object -Skip 1)) {
        $start.ArgumentList.Add($argument)
    }
    foreach ($argument in @(
        'run', $workflow, '--task', 'focus-area-cache-reuse',
        '--model', $Model, '--output-dir', [IO.Path]::GetFullPath($OutputDirectory, $checkout)
    )) {
        $start.ArgumentList.Add($argument)
    }
    if ($KeepWorkspace) {
        $start.ArgumentList.Add('--keep-workspace')
    }

    $process = [Diagnostics.Process]::Start($start)
    try {
        $process.WaitForExit()
        $global:LASTEXITCODE = $process.ExitCode
        if ($process.ExitCode -ne 0) {
            throw "Waza failed with exit code $($process.ExitCode)."
        }
    } finally {
        $process.Dispose()
    }
} finally {
    foreach ($name in $shimEnvironment.Keys) {
        if ($null -eq $previousEnvironment[$name]) {
            Remove-Item -LiteralPath "Env:$name" -ErrorAction SilentlyContinue
        } else {
            [Environment]::SetEnvironmentVariable(
                $name, $previousEnvironment[$name], 'Process'
            )
        }
    }
    if (-not $KeepWorkspace) {
        Remove-Item -LiteralPath $root -Recurse -Force -ErrorAction SilentlyContinue
    }
}
