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
            [switch] $LightweightPester,
            [switch] $NativePrerequisiteSucceeds,
            [switch] $MissingNativeExecutable,
            [switch] $MissingHelper,
            [string] $NativePesterName = 'SsReviewGitDiff.Tests.ps1',
            [string[]] $NativePesterNames = @(),
            [string[]] $FullNameFilter = @(),
            [string] $NativePesterContent,
            [int] $PreviousExit = 0,
            [int] $TestExit = 0
        )

        $root = Join-Path $TestDrive ([guid]::NewGuid().ToString('N'))
        New-Item -ItemType Directory -Path $root | Out-Null
        $scripts = Join-Path $root 'scripts'
        New-Item -ItemType Directory -Path $scripts -Force | Out-Null
        $tests = Join-Path $root 'tests'
        New-Item -ItemType Directory -Path $tests -Force | Out-Null
        $runner = Join-Path $scripts 'Invoke-Tests.ps1'
        Copy-Item -LiteralPath $script:TestRunner -Destination $runner
        if ($LightweightPester) {
            $runnerText = [IO.File]::ReadAllText($runner).Replace(
                '[PesterConfiguration]::Default',
                'New-LightweightPesterConfiguration'
            )
            [IO.File]::WriteAllText($runner, $runnerText)
        }
        $test = Join-Path $tests 'Sample.Tests.ps1'
        $sampleMarker = Join-Path $root 'sample-passed.txt'
        $log = Join-Path $root 'cargo-calls.txt'
        $pesterLog = Join-Path $root 'pester-configuration.json'
        $truth = if ($FailPester) { '$false' } else { '$true' }
        [IO.File]::WriteAllText(
            $test,
            "Describe 'fixture' { It 'reports the requested outcome' { `$global:LASTEXITCODE = $TestExit; $truth | Should -BeTrue; [IO.File]::WriteAllText('$($sampleMarker.Replace("'", "''"))', 'passed') } }"
        )
        if ($FailNativePester) {
            $names = if ($NativePesterNames) { $NativePesterNames } else { @($NativePesterName) }
            foreach ($name in $names) {
                $path = Join-Path $tests $name
                [IO.Directory]::CreateDirectory((Split-Path -Parent $path)) | Out-Null
                [IO.File]::WriteAllText($path, "throw 'A blocked native consumer must not run'")
            }
        }
        if ($NativePrerequisiteSucceeds -or $NativePesterContent) {
            $path = Join-Path $tests $NativePesterName
            [IO.Directory]::CreateDirectory((Split-Path -Parent $path)) | Out-Null
            $content = if ($NativePesterContent) {
                $NativePesterContent
            } else {
                @'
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
'@.Replace('__HELPER_NAMES__', $(if ($NativePesterName -eq 'SsReviewSharedFiles.Tests.ps1') {
                    "'SS_AI_FINDING_TEST_EXECUTABLE', " +
                    "'SS_AI_AUDIT_TEST_EXECUTABLE', " +
                    "'SS_AI_REVIEW_WORK_TEST_EXECUTABLE'"
                } else {
                    ''
                }))
            }
            [IO.File]::WriteAllText($path, $content)
        }
        $testPath = if ($FailNativePester -or $NativePrerequisiteSucceeds -or $NativePesterContent) {
            $tests
        } else {
            $test
        }
        $suiteArgument = if ($Suite) { " -Suite $Suite" } else { '' }
        $filterArgument = if ($FullNameFilter) {
            $values = @($FullNameFilter | ForEach-Object { "'$($_.Replace("'", "''"))'" }) -join ', '
            " -FullNameFilter @($values)"
        } else {
            ''
        }
        $lightweightPesterCode = if ($LightweightPester) {
            @'
function New-LightweightPesterConfiguration {
    [pscustomobject]@{
        Run = [pscustomobject]@{
            Path = [string[]]@()
            ExcludePath = [string[]]@()
            Exit = $false
            PassThru = $false
        }
        Filter = [pscustomobject]@{
            FullName = [string[]]@()
        }
        Output = [pscustomobject]@{
            Verbosity = ''
        }
    }
}

function Get-Module {
    param($Name, [switch] $ListAvailable)

    if ($Name -eq 'Pester') {
        return [pscustomobject]@{
            Path = 'lightweight-pester'
            Version = [version]'5.0.0'
        }
    }
    Microsoft.PowerShell.Core\Get-Module @PSBoundParameters
}

function Import-Module {
    param($Name, [switch] $Force)
}

function Invoke-Pester {
    param($Configuration)

    [ordered]@{
        path = @($Configuration.Run.Path)
        excludePath = @($Configuration.Run.ExcludePath)
        fullName = @($Configuration.Filter.FullName)
        exit = $Configuration.Run.Exit
        passThru = $Configuration.Run.PassThru
        verbosity = $Configuration.Output.Verbosity
    } | ConvertTo-Json -Depth 5 -Compress |
        Set-Content -LiteralPath '__PESTER_LOG__' -NoNewline
    [pscustomobject]@{
        Result = if (__FAIL_PESTER__) { 'Failed' } else { 'Passed' }
    }
}
'@.
                Replace('__PESTER_LOG__', $pesterLog.Replace("'", "''")).
                Replace('__FAIL_PESTER__', $(if ($FailPester) { '$true' } else { '$false' }))
        } else {
            ''
        }

        # Distinct nonzero statuses identify which command boundary supplied a failure.
        $clippyExit = if ($FailClippy) { 19 } else { 0 }
        $rustTestExit = if ($FailRustTests) { 27 } else { 0 }
        $code = @'
#Requires -Version 7.6

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $true

__LIGHTWEIGHT_PESTER__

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
& '__RUNNER__' -Path '__TEST__'__SUITE____FILTER__
exit $LASTEXITCODE
'@
        $code = $code.Replace('__LOG__', $log.Replace("'", "''")).
            Replace('__CLIPPY_EXIT__', [string]$clippyExit).
            Replace('__RUST_TEST_EXIT__', [string]$rustTestExit).
            Replace('__RUNNER__', $runner.Replace("'", "''")).Replace('__TEST__', $testPath.Replace("'", "''")).
            Replace('__SUITE__', $suiteArgument).Replace('__FILTER__', $filterArgument).
            Replace('__PREVIOUS_EXIT__', [string]$PreviousExit).
            Replace('__ROOT__', $root.Replace("'", "''")).
            Replace('__NATIVE_SUCCEEDS__', $(if ($NativePrerequisiteSucceeds) { '$true' } else { '$false' })).
            Replace('__MISSING_NATIVE__', $(if ($MissingNativeExecutable) { '$true' } else { '$false' })).
            Replace('__MISSING_HELPER__', $(if ($MissingHelper) { '$true' } else { '$false' })).
            Replace('__FAIL_HELPER__', $(if ($FailHelper) { '$true' } else { '$false' })).
            Replace('__LIGHTWEIGHT_PESTER__', $lightweightPesterCode)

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
                samplePassed = Test-Path -LiteralPath $sampleMarker -PathType Leaf
                pester = if (Test-Path $pesterLog) {
                    Get-Content -LiteralPath $pesterLog -Raw | ConvertFrom-Json
                } else {
                    $null
                }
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
        $result = Invoke-TestRunnerFixture -Suite All -FailNativePester -LightweightPester
        $result.calls | Should -Be @('build', 'clippy', 'test') -Because $result.output
        $result.code | Should -Not -Be 0
        @($result.pester.path) | Should -HaveCount 1
        @($result.pester.excludePath | ForEach-Object { Split-Path -Leaf $_ }) |
            Should -Be @('SsReviewGitDiff.Tests.ps1')
        $result.pester.exit | Should -BeFalse
        $result.pester.passThru | Should -BeTrue
    }

    It 'runs independent Pester tests while skipping a blocked native consumer' {
        $result = Invoke-TestRunnerFixture -FailNativePester
        $result.calls | Should -Be @('build') -Because $result.output
        $result.code | Should -Not -Be 0
        $result.samplePassed | Should -BeTrue -Because $result.output
        $result.output | Should -Match 'reports the requested outcome'
        $result.output | Should -Not -Match 'A blocked native consumer must not run'
    }

    It 'builds the native prerequisite for every native consumer' {
        $names = @(
            'SsReviewPowerShellInterop.Tests.ps1',
            'SsReviewReportTools.Tests.ps1',
            'SsReviewNativePublicationPreflight.Tests.ps1',
            'SsReviewPublishOverviewCaller.Tests.ps1',
            'SsReviewPullRequestQueryExamples.Tests.ps1',
            'SsReviewPullRequestContext.Tests.ps1',
            'SsReviewPullRequestShape.Tests.ps1',
            'SsReviewSelfReview.Tests.ps1',
            'SsReviewSharedFiles.Tests.ps1',
            'SsReviewWork.Tests.ps1',
            'SsReviewCoverageBatch.Tests.ps1'
        )
        $result = Invoke-TestRunnerFixture -FailNativePester -NativePesterNames $names -LightweightPester
        $result.calls | Should -Be @('build') -Because $result.output
        $result.code | Should -Not -Be 0
        @($result.pester.excludePath | ForEach-Object { Split-Path -Leaf $_ } |
            Sort-Object) | Should -Be @($names | Sort-Object)
    }

    It 'matches native consumers by repository-relative path' {
        $names = @(
            'SSReviewCoverageBatch.Tests.ps1'
            'ss-review-measurement\SsReviewCoverageBatch.Tests.ps1'
            'unregistered\SsReviewCoverageBatch.Tests.ps1'
        )
        $result = Invoke-TestRunnerFixture -FailNativePester -NativePesterNames $names -LightweightPester

        $result.calls | Should -Be @('build') -Because $result.output
        $result.code | Should -Not -Be 0
        $relativeExclusions = @($result.pester.excludePath | ForEach-Object {
            $_.Replace('\', '/').Substring($_.Replace('\', '/').IndexOf('/tests/') + 1)
        } | Sort-Object)
        $relativeExclusions | Should -Be @(@(
            'tests/ss-review-measurement/SsReviewCoverageBatch.Tests.ps1'
        ) | Sort-Object)
    }

    It 'does not build native prerequisites when the filter selects only a non-native test' {
        $result = Invoke-TestRunnerFixture -NativePrerequisiteSucceeds `
            -FullNameFilter '*reports the requested outcome*'

        $result.code | Should -Be 0 -Because $result.output
        $result.calls | Should -BeNullOrEmpty
        $result.samplePassed | Should -BeTrue -Because $result.output
    }

    It 'builds native prerequisites for multiple full-name filters' {
        $content = @'
Describe 'native' {
    It 'native selected by another filter' { $true | Should -BeTrue }
}
'@
        $result = Invoke-TestRunnerFixture -NativePrerequisiteSucceeds -NativePesterContent $content `
            -FullNameFilter @('*reports the requested outcome*', '*native selected by another filter*')

        $result.code | Should -Be 0 -Because $result.output
        $result.calls | Should -Be @('build') -Because $result.output
        $result.samplePassed | Should -BeTrue -Because $result.output
    }

    It 'does not build native prerequisites when no tests match the filters' {
        $result = Invoke-TestRunnerFixture -NativePrerequisiteSucceeds `
            -FullNameFilter @('*not a matching test*', '*also not a matching test*')

        $result.code | Should -Be 0 -Because $result.output
        $result.calls | Should -BeNullOrEmpty
        $result.samplePassed | Should -BeFalse
    }

    It 'builds a native prerequisite for a runnable <Scenario> test' -ForEach @(
        @{
            Scenario = 'nested context'
            Filter = '*native nested runnable*'
            Content = @'
Describe 'native' {
    Context 'nested' {
        It 'native nested runnable' { $true | Should -BeTrue }
    }
}
'@
        }
        @{
            Scenario = '-ForEach parameter'
            Filter = '*native parameter <Case>*'
            Content = @'
Describe 'native' {
    It 'native parameter <Case>' -ForEach @(
        @{ Case = 'one' }
        @{ Case = 'two' }
    ) {
        $true | Should -BeTrue
    }
}
'@
        }
    ) {
        $result = Invoke-TestRunnerFixture -NativePrerequisiteSucceeds `
            -NativePesterContent $Content -FullNameFilter $Filter

        $result.code | Should -Be 0 -Because $result.output
        $result.calls | Should -Be @('build') -Because $result.output
    }

    It 'does not build a native prerequisite when the filter selects only skipped tests' {
        $content = @'
Describe 'native' {
    It 'native skipped' -Skip { $true | Should -BeTrue }
}
'@
        $result = Invoke-TestRunnerFixture -NativePesterContent $content `
            -FullNameFilter '*native skipped*'

        $result.code | Should -Be 0 -Because $result.output
        $result.calls | Should -BeNullOrEmpty
    }

    It 'reports Pester discovery errors before building native prerequisites' {
        $result = Invoke-TestRunnerFixture -FailNativePester `
            -FullNameFilter '*reports the requested outcome*'

        $result.code | Should -Not -Be 0
        $result.calls | Should -BeNullOrEmpty
        $result.output | Should -Match 'Pester discovery failed'
        $result.output | Should -Match 'A blocked native consumer must not run'
    }

    It 'runs Rust checks after a Pester discovery failure in the All suite' {
        $result = Invoke-TestRunnerFixture -Suite All -FailNativePester `
            -FullNameFilter '*reports the requested outcome*'

        $result.code | Should -Not -Be 0
        $result.calls | Should -Be @('clippy', 'test') -Because $result.output
        $result.output | Should -Match 'Pester discovery failed'
        $result.output | Should -Match 'A blocked native consumer must not run'
    }

    It 'prepares concurrency helpers for <Name>' -ForEach @(
        @{ Name = 'SsReviewSharedFiles.Tests.ps1' }
    ) {
        $result = Invoke-TestRunnerFixture -NativePrerequisiteSucceeds -NativePesterName $Name
        $result.code | Should -Be 0 -Because $result.output
        $result.calls | Should -Be @('build', 'test') -Because $result.output
        $result.output | Should -Match 'receives the prebuilt test executable'
    }

    It 'blocks only <Name> when its helper preparation fails' -ForEach @(
        @{ Name = 'SsReviewSharedFiles.Tests.ps1' }
    ) {
        $result = Invoke-TestRunnerFixture -NativePrerequisiteSucceeds -FailHelper -NativePesterName $Name -LightweightPester
        $result.code | Should -Not -Be 0
        $result.calls | Should -Be @('build', 'test') -Because $result.output
        $result.output | Should -Match 'Building the concurrency test prerequisites failed'
        @($result.pester.excludePath | ForEach-Object { Split-Path -Leaf $_ }) |
            Should -Be @($Name)
    }

    It 'fails explicitly if the built native executable cannot be acquired' {
        $result = Invoke-TestRunnerFixture -NativePrerequisiteSucceeds -MissingNativeExecutable -LightweightPester
        $result.code | Should -Not -Be 0
        $result.output | Should -Match 'Could not identify the native review test executable'
        @($result.pester.excludePath) | Should -HaveCount 1
    }

    It 'discards partially acquired helpers and still runs independent tests' {
        $result = Invoke-TestRunnerFixture -NativePrerequisiteSucceeds -MissingHelper -NativePesterName 'SsReviewSharedFiles.Tests.ps1' -LightweightPester
        $result.code | Should -Not -Be 0
        $result.output | Should -Match 'Could not identify the review_work concurrency test executable'
        @($result.pester.excludePath | ForEach-Object { Split-Path -Leaf $_ }) |
            Should -Be @('SsReviewSharedFiles.Tests.ps1')
    }

    It 'rejects combining Rust-only selection with Pester paths' {
        {
            & $script:TestRunner -Suite Rust -Path $script:TestRunner
        } | Should -Throw '*cannot be combined*'
    }
}
