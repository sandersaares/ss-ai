BeforeAll {
    Set-StrictMode -Version Latest
    $ErrorActionPreference = 'Stop'
    $script:TestRunner = Join-Path (Split-Path -Parent $PSScriptRoot) 'scripts\Invoke-Tests.ps1'

    # A child hosts the actual runner and Pester. Cargo is a command-boundary fixture,
    # keeping test dispatch independent of native builds or a global tool installation.
    function Invoke-TestRunnerFixture {
        param(
            [string] $Suite,
            [switch] $FailPester,
            [switch] $FailClippy,
            [switch] $FailRustTests,
            [switch] $FailNativePester,
            [switch] $FailHelper,
            [switch] $NativePrerequisiteSucceeds,
            [switch] $MissingNativeExecutable,
            [switch] $MissingHelper,
            [string] $NativePesterName = 'SsReviewGitDiff.Tests.ps1',
            [int] $PreviousExit = 0,
            [int] $TestExit = 0
        )

        $root = Join-Path $TestDrive ([guid]::NewGuid().ToString('N'))
        New-Item -ItemType Directory -Path $root | Out-Null
        $scripts = Join-Path $root 'scripts'
        New-Item -ItemType Directory -Path $scripts -Force | Out-Null
        $runner = Join-Path $scripts 'Invoke-Tests.ps1'
        Copy-Item -LiteralPath $script:TestRunner -Destination $runner
        $test = Join-Path $root 'Sample.Tests.ps1'
        $log = Join-Path $root 'cargo-calls.txt'
        $truth = if ($FailPester) { '$false' } else { '$true' }
        [IO.File]::WriteAllText($test, "Describe 'fixture' { It 'reports the requested outcome' { `$global:LASTEXITCODE = $TestExit; $truth | Should -BeTrue } }")
        if ($FailNativePester) {
            [IO.File]::WriteAllText((Join-Path $root $NativePesterName), "throw 'A blocked native consumer must not run'")
        }
        if ($NativePrerequisiteSucceeds) {
            [IO.File]::WriteAllText((Join-Path $root $NativePesterName), @'
#Requires -Version 7.6

BeforeAll {
    Set-StrictMode -Version Latest
    $ErrorActionPreference = 'Stop'
    $PSNativeCommandUseErrorActionPreference = $true
}

Describe 'prepared helper' {
    It 'receives the prebuilt test executable' {
        $name = if ($IsWindows) { 'ss-ai.exe' } else { 'ss-ai' }
        $nativeExecutable = Join-Path (($env:PATH -split [IO.Path]::PathSeparator)[0]) $name
        Test-Path -LiteralPath $nativeExecutable -PathType Leaf | Should -BeTrue
        foreach ($envName in @(__HELPER_NAMES__)) {
            $helper = [Environment]::GetEnvironmentVariable($envName)
            $helper | Should -Not -BeNullOrEmpty
            Test-Path -LiteralPath $helper -PathType Leaf | Should -BeTrue
            [IO.File]::ReadAllText($helper) | Should -Be 'fixture'
        }
    }
}
'@.Replace('__HELPER_NAMES__', $(if ($NativePesterName -eq 'SsReviewWorkerInput.Tests.ps1') {
                    "'SS_AI_WORKER_INPUT_TEST_EXECUTABLE'"
                } elseif ($NativePesterName -eq 'SsReviewSharedFiles.Tests.ps1') {
                    "'SS_AI_FINDING_TEST_EXECUTABLE', " +
                    "'SS_AI_AUDIT_TEST_EXECUTABLE', " +
                    "'SS_AI_REVIEW_WORK_TEST_EXECUTABLE'"
                } else {
                    ''
                })))
        }
        $testPath = if ($FailNativePester -or $NativePrerequisiteSucceeds) { $root } else { $test }
        $suiteArgument = if ($Suite) { " -Suite $Suite" } else { '' }

        # Distinct nonzero statuses identify which command boundary supplied a failure.
        $clippyExit = if ($FailClippy) { 19 } else { 0 }
        $rustTestExit = if ($FailRustTests) { 27 } else { 0 }
        $code = @'
#Requires -Version 7.6

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $true
if ($PSVersionTable.PSVersion -lt [version]'7.6') {
    throw 'PowerShell 7.6 or later is required.'
}

# Supply Cargo discovery without depending on an installed native toolchain.
function Get-Command {
    param($Name, $CommandType, $ErrorAction)

    if ($Name -eq 'cargo') {
        return [pscustomobject]@{ Name = 'cargo' }
    }
    Microsoft.PowerShell.Core\Get-Command @PSBoundParameters
}

# Emit only the build artifacts and statuses that the runner consumes.
function cargo {
    [IO.File]::AppendAllText('__LOG__', "$($args[0])`n")
    if ($args[0] -eq 'build') {
        $global:LASTEXITCODE = if (__NATIVE_SUCCEEDS__) { 0 } else { 29 }
        if (__NATIVE_SUCCEEDS__) {
            $name = if ($IsWindows) { 'ss-ai.exe' } else { 'ss-ai' }
            $debugDir = Join-Path '__ROOT__' 'target/debug'
            [IO.Directory]::CreateDirectory($debugDir) | Out-Null
            $executable = Join-Path $debugDir $name
            [IO.File]::WriteAllText($executable, 'native executable')
            if (__MISSING_NATIVE__) { [IO.File]::Delete($executable) }
            @{
                reason = 'compiler-artifact'
                target = @{ name = 'ss-ai'; kind = @('bin') }
                executable = $executable
            } | ConvertTo-Json -Compress
        }
        return
    }
    if ($args[0] -eq 'test' -and $args -contains '--no-run') {
        $global:LASTEXITCODE = if (__FAIL_HELPER__) { 31 } else { 0 }
        if (__FAIL_HELPER__) { return }
        $depsDir = Join-Path '__ROOT__' 'target/debug/deps'
        [IO.Directory]::CreateDirectory($depsDir) | Out-Null
        for ($index = 0; $index -lt $args.Count; $index++) {
            if ($args[$index] -ne '--test') { continue }
            $target = $args[$index + 1]
            $executable = Join-Path $depsDir "$target-helper"
            [IO.File]::WriteAllText($executable, 'fixture')
            if (__MISSING_HELPER__ -and $target -in @('review_work', 'worker_input')) {
                [IO.File]::Delete($executable)
            }
            @{
                reason = 'compiler-artifact'
                target = @{ name = $target }
                executable = $executable
            } | ConvertTo-Json -Compress
        }
        return
    }

    if ($args[0] -eq 'clippy') {
        $global:LASTEXITCODE = __CLIPPY_EXIT__
        return
    }
    $global:LASTEXITCODE = __RUST_TEST_EXIT__
}

$global:LASTEXITCODE = __PREVIOUS_EXIT__
& '__RUNNER__' -Path '__TEST__'__SUITE__
exit $LASTEXITCODE
'@
        $code = $code.Replace('__LOG__', $log.Replace("'", "''")).
            Replace('__CLIPPY_EXIT__', [string]$clippyExit).
            Replace('__RUST_TEST_EXIT__', [string]$rustTestExit).
            Replace('__RUNNER__', $runner.Replace("'", "''")).Replace('__TEST__', $testPath.Replace("'", "''")).
            Replace('__SUITE__', $suiteArgument).Replace('__PREVIOUS_EXIT__', [string]$PreviousExit).
            Replace('__ROOT__', $root.Replace("'", "''")).
            Replace('__NATIVE_SUCCEEDS__', $(if ($NativePrerequisiteSucceeds) { '$true' } else { '$false' })).
            Replace('__MISSING_NATIVE__', $(if ($MissingNativeExecutable) { '$true' } else { '$false' })).
            Replace('__MISSING_HELPER__', $(if ($MissingHelper) { '$true' } else { '$false' })).
            Replace('__FAIL_HELPER__', $(if ($FailHelper) { '$true' } else { '$false' }))

        $start = [Diagnostics.ProcessStartInfo]::new((Get-Process -Id $PID).Path)
        $start.UseShellExecute = $false
        $start.RedirectStandardOutput = $true
        $start.RedirectStandardError = $true
        foreach ($argument in @('-NoProfile', '-NonInteractive', '-EncodedCommand', [Convert]::ToBase64String([Text.Encoding]::Unicode.GetBytes($code)))) {
            $start.ArgumentList.Add($argument)
        }

        $process = [Diagnostics.Process]::Start($start)
        try {
            $errorTask = $process.StandardError.ReadToEndAsync()
            $output = $process.StandardOutput.ReadToEnd()
            $process.WaitForExit()

            @{
                code = $process.ExitCode
                output = $output + $errorTask.GetAwaiter().GetResult()
                calls = if (Test-Path $log) { @(Get-Content $log) } else { @() }
            }
        } finally {
            $process.Dispose()
        }
    }
}

Describe 'Repository test entry point' {
    It 'keeps an explicit Pester path focused' {
        $result = Invoke-TestRunnerFixture
        $result.code | Should -Be 0 -Because $result.output
        $result.calls | Should -BeNullOrEmpty
    }

    It 'clears a successful Pester run after nonzero native exit values' {
        $result = Invoke-TestRunnerFixture -PreviousExit 17 -TestExit 23
        $result.code | Should -Be 0 -Because $result.output
        $result.calls | Should -BeNullOrEmpty
    }

    It 'runs both Rust checks after Pester and preserves a <Failure> failure' -ForEach @(
        @{ Failure = 'Pester'; FailPester = $true; FailClippy = $false; FailRustTests = $false }
        @{ Failure = 'Clippy'; FailPester = $false; FailClippy = $true; FailRustTests = $false }
        @{ Failure = 'Rust tests'; FailPester = $false; FailClippy = $false; FailRustTests = $true }
    ) {
        $result = Invoke-TestRunnerFixture -Suite All -FailPester:$FailPester -FailClippy:$FailClippy -FailRustTests:$FailRustTests
        $result.calls | Should -Be @('clippy', 'test') -Because $result.output
        $result.code | Should -Not -Be 0
    }

    It 'blocks only dependent Pester files after a prerequisite failure and preserves it across Rust checks' {
        $result = Invoke-TestRunnerFixture -Suite All -FailNativePester
        $result.calls | Should -Be @('build', 'clippy', 'test') -Because $result.output
        $result.code | Should -Not -Be 0
        $result.output | Should -Match 'reports the requested outcome'
        $result.output | Should -Not -Match 'A blocked native consumer must not run'
    }

    It 'builds the native prerequisite for <Name>' -ForEach @(
        @{ Name = 'SsReviewFindingModel.Tests.ps1' }
        @{ Name = 'SsReviewReportTools.Tests.ps1' }
        @{ Name = 'SsReviewNativePublicationPreflight.Tests.ps1' }
        @{ Name = 'SsReviewPublishOverviewCaller.Tests.ps1' }
        @{ Name = 'SsReviewPullRequestQueryExamples.Tests.ps1' }
        @{ Name = 'SsReviewPullRequestContext.Tests.ps1' }
        @{ Name = 'SsReviewPullRequestShape.Tests.ps1' }
        @{ Name = 'SsReviewSelfReview.Tests.ps1' }
        @{ Name = 'SsReviewSharedFiles.Tests.ps1' }
        @{ Name = 'SsReviewWork.Tests.ps1' }
        @{ Name = 'SsReviewCoverageBatch.Tests.ps1' }
    ) {
        $result = Invoke-TestRunnerFixture -FailNativePester -NativePesterName $Name
        $result.calls | Should -Be @('build') -Because $result.output
        $result.code | Should -Not -Be 0
        $result.output | Should -Not -Match 'A blocked native consumer must not run'
    }

    It 'prepares concurrency helpers for <Name>' -ForEach @(
        @{ Name = 'SsReviewSharedFiles.Tests.ps1' }
        @{ Name = 'SsReviewWorkerInput.Tests.ps1' }
    ) {
        $result = Invoke-TestRunnerFixture -NativePrerequisiteSucceeds -NativePesterName $Name
        $result.code | Should -Be 0 -Because $result.output
        $result.calls | Should -Be @('build', 'test') -Because $result.output
        $result.output | Should -Match 'receives the prebuilt test executable'
    }

    It 'blocks only <Name> when its helper preparation fails' -ForEach @(
        @{ Name = 'SsReviewSharedFiles.Tests.ps1' }
        @{ Name = 'SsReviewWorkerInput.Tests.ps1' }
    ) {
        $result = Invoke-TestRunnerFixture -NativePrerequisiteSucceeds -FailHelper -NativePesterName $Name
        $result.code | Should -Not -Be 0
        $result.calls | Should -Be @('build', 'test') -Because $result.output
        $result.output | Should -Match 'Building the concurrency test prerequisites failed'
        $result.output | Should -Match 'reports the requested outcome'
        $result.output | Should -Not -Match 'receives the prebuilt test executable'
    }

    It 'fails explicitly if the built native executable cannot be acquired' {
        $result = Invoke-TestRunnerFixture -NativePrerequisiteSucceeds -MissingNativeExecutable
        $result.code | Should -Not -Be 0
        $result.output | Should -Match 'Could not identify the native review test executable'
        $result.output | Should -Not -Match 'receives the prebuilt test executable'
    }

    It 'fails explicitly if a built concurrency helper cannot be acquired' {
        $result = Invoke-TestRunnerFixture -NativePrerequisiteSucceeds -MissingHelper -NativePesterName 'SsReviewWorkerInput.Tests.ps1'
        $result.code | Should -Not -Be 0
        $result.output | Should -Match 'Could not identify the worker_input concurrency test executable'
        $result.output | Should -Not -Match 'receives the prebuilt test executable'
    }

    It 'discards partially acquired helpers and still runs independent tests' {
        $result = Invoke-TestRunnerFixture -NativePrerequisiteSucceeds -MissingHelper -NativePesterName 'SsReviewSharedFiles.Tests.ps1'
        $result.code | Should -Not -Be 0
        $result.output | Should -Match 'Could not identify the review_work concurrency test executable'
        $result.output | Should -Match 'reports the requested outcome'
        $result.output | Should -Not -Match 'receives the prebuilt test executable'
    }

    It 'rejects combining Rust-only selection with Pester paths' {
        $result = Invoke-TestRunnerFixture -Suite Rust
        $result.code | Should -Not -Be 0
        $result.output | Should -Match 'cannot be combined'
        $result.calls | Should -BeNullOrEmpty
    }
}
