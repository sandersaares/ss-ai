#Requires -Version 7.6

[CmdletBinding(PositionalBinding = $false)]
param(
    [string[]] $Path = @((Join-Path $PSScriptRoot '..\tests')),
    [ValidateSet('All', 'Pester', 'Rust')]
    [string] $Suite = 'All',
    [string[]] $FullNameFilter,
    [string[]] $RustTest,
    [string] $RustFilter
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'

# Native failures are collected explicitly so independent suites can still finish.
$PSNativeCommandUseErrorActionPreference = $false

# A focused path selects Pester only, unless the caller deliberately selects All.
if ($PSBoundParameters.ContainsKey('Path') -and -not $PSBoundParameters.ContainsKey('Suite')) {
    $Suite = 'Pester'
}
if ($Suite -eq 'Rust' -and $PSBoundParameters.ContainsKey('Path')) {
    throw '-Path selects Pester files and cannot be combined with -Suite Rust.'
}
if ($Suite -eq 'Pester' -and ($RustTest -or $RustFilter)) {
    throw 'Rust test selection requires -Suite Rust or All.'
}

function Invoke-TestPhase {
    [CmdletBinding(PositionalBinding = $false)]
    param(
        [Parameter(Mandatory)]
        [string] $Name,

        [Parameter(Mandatory)]
        [scriptblock] $Action
    )

    $stopwatch = [Diagnostics.Stopwatch]::StartNew()
    try {
        & $Action
    } finally {
        $stopwatch.Stop()
        Write-Host ("{0} elapsed: {1:0.00}s" -f $Name, $stopwatch.Elapsed.TotalSeconds)
    }
}

$failed = $false
if ($Suite -in @('All', 'Pester')) {
    $nativeBuildRoot = $null
    try {
    # Review suites invoke the real shared parser, including through child scripts.
    # Build only when those suites are selected, never use a developer's installed
    # executable or run unrelated Rust tests for a focused Pester invocation.
    $nativeConsumers = @(
        'Generate-Inventory.Tests.ps1', 'Graders.Tests.ps1',
        'SsDocAuditNative.Tests.ps1',
        'SsAutoreapprove.Tests.ps1', 'SsAutoreapproveFocusAreaE2eGrader.Tests.ps1',
        'SsReviewCoverageBatch.Tests.ps1', 'SsReviewFocusAreaCache.Tests.ps1', 'SsReviewFocusAreaPreparation.Tests.ps1',
        'SsReviewInstructionSources.Tests.ps1', 'SsReviewEvaluationInstructionFixture.Tests.ps1',
        'SsReviewFindingDecisions.Tests.ps1',
        'SsReviewFindingMarkdown.Tests.ps1', 'SsReviewFindingModel.Tests.ps1',
        'SsReviewGitDiff.Tests.ps1', 'SsReviewPublicationGitHub.Tests.ps1',
        'SsReviewPublicationPlan.Tests.ps1',
        'SsReviewPullRequestAnchor.Tests.ps1', 'SsReviewTrackerPublication.Tests.ps1',
        'SsReviewTrackerGitHub.Tests.ps1', 'SsReviewTrackerAzureDevOps.Tests.ps1',
        'SsReviewPullRequestAuthorship.Tests.ps1', 'SsReviewPullRequestContext.Tests.ps1',
        'SsReviewPullRequestExecutables.Tests.ps1', 'SsReviewPullRequestShape.Tests.ps1',
        'SsReviewNativeCaptureParity.Tests.ps1', 'SsReviewNativePublicationPreflight.Tests.ps1',
        'SsReviewNativeTrackerIntegration.Tests.ps1',
        'SsReviewPullRequestQueryExamples.Tests.ps1',
        'SsReviewReportTools.Tests.ps1',
        'SsReviewPublishOverviewCaller.Tests.ps1', 'SsReviewSelfReview.Tests.ps1',
        'SsReviewSharedFiles.Tests.ps1',
        'SsReviewWork.Tests.ps1', 'SsReviewWorkerInput.Tests.ps1'
    )
    $selected = @(Get-ChildItem -LiteralPath $Path -Recurse -File | Where-Object Name -In $nativeConsumers)
    $blockedPesterPaths = @()
    $nativeReady = $false
    $sharedTestExecutables = @{}
    $nativeExecutableDirectory = $null

    if ($selected.Count -gt 0) {
        $nativeBuildRoot = Join-Path ([IO.Path]::GetTempPath()) `
            ('ss-ai-pester-native-' + [Guid]::NewGuid().ToString('N'))
        $null = New-Item -ItemType Directory -Path $nativeBuildRoot
        Push-Location -LiteralPath (Split-Path -Parent $PSScriptRoot)
        try {
            $messages = @(
                & cargo build --package ss-ai --locked --quiet --message-format json `
                    --target-dir $nativeBuildRoot
            )
            if ($LASTEXITCODE -ne 0) {
                throw 'Building the native review test prerequisite failed.'
            }
            $executables = @($messages | ForEach-Object {
                $message = $_ | ConvertFrom-Json
                if ($message.reason -eq 'compiler-artifact' -and $message.target.name -eq 'ss-ai' -and
                    $message.target.kind -contains 'bin' -and $message.executable) {
                    $message.executable
                }
            })
            if ($executables.Count -ne 1 -or -not (Test-Path -LiteralPath $executables[0] -PathType Leaf)) {
                throw 'Could not identify the native review test executable.'
            }
            $nativeExecutableDirectory = Split-Path -Parent $executables[0]
            $nativeReady = $true
        } catch {
            # Only native-consuming Pester files depend on this build; unrelated checks still run.
            Write-Host "Pester prerequisite failed: $_"
            $blockedPesterPaths = @($selected.FullName)
            $failed = $true
        } finally {
            Pop-Location
        }
    }

    $sharedFileTests = @($selected | Where-Object Name -EQ 'SsReviewSharedFiles.Tests.ps1')
    $workerInputTests = @($selected | Where-Object Name -EQ 'SsReviewWorkerInput.Tests.ps1')
    $concurrencyTargets = @()
    if ($sharedFileTests.Count -gt 0) { $concurrencyTargets += @('finding_plans', 'audit', 'review_work') }
    if ($workerInputTests.Count -gt 0) { $concurrencyTargets += 'worker_input' }
    if ($nativeReady -and $concurrencyTargets.Count -gt 0) {
        Push-Location -LiteralPath (Split-Path -Parent $PSScriptRoot)
        try {
            # Prepare the process helper before tests acquire any shared locks.
            $targetArguments = @($concurrencyTargets | ForEach-Object { '--test'; $_ })
            $messages = @(
                & cargo test --package ss-ai-review-workflow @targetArguments `
                    --no-run --locked --message-format json --target-dir $nativeBuildRoot
            )
            if ($LASTEXITCODE -ne 0) {
                throw 'Building the concurrency test prerequisites failed.'
            }
            foreach ($target in $concurrencyTargets) {
                $executables = @($messages | ForEach-Object {
                    $message = $_ | ConvertFrom-Json
                    if ($message.reason -eq 'compiler-artifact' -and $message.target.name -eq $target -and $message.executable) {
                        $message.executable
                    }
                })
                if ($executables.Count -ne 1 -or -not (Test-Path -LiteralPath $executables[0] -PathType Leaf)) {
                    throw "Could not identify the $target concurrency test executable."
                }
                $sharedTestExecutables[$target] = $executables[0]
            }
        } catch {
            Write-Host "Pester prerequisite failed: $_"
            $sharedTestExecutables.Clear()
            $blockedPesterPaths += @($sharedFileTests | ForEach-Object FullName) +
                @($workerInputTests | ForEach-Object FullName)
            $failed = $true
        } finally {
            Pop-Location
        }
    }

    $pester = Get-Module -ListAvailable Pester |
        Where-Object { $_.Version.Major -eq 5 } |
        Sort-Object Version -Descending |
        Select-Object -First 1
    if (-not $pester) {
        throw 'Pester 5 is required. Install it for the current user before running this offline test suite.'
    }

    Import-Module $pester.Path -Force
    $configuration = [PesterConfiguration]::Default
    $configuration.Run.Path = $Path
    $configuration.Run.ExcludePath = $blockedPesterPaths
    if ($FullNameFilter) {
        $configuration.Filter.FullName = $FullNameFilter
    }

    # Pester must return control so a failing suite does not suppress Rust checks.
    $configuration.Run.Exit = $false
    $configuration.Run.PassThru = $true
    $configuration.Output.Verbosity = 'Detailed'

    $originalPath = $env:PATH
    $originalFindingTestExecutable = $env:SS_AI_FINDING_TEST_EXECUTABLE
    $originalAuditTestExecutable = $env:SS_AI_AUDIT_TEST_EXECUTABLE
    $originalReviewWorkTestExecutable = $env:SS_AI_REVIEW_WORK_TEST_EXECUTABLE
    $originalWorkerInputTestExecutable = $env:SS_AI_WORKER_INPUT_TEST_EXECUTABLE
    try {
        if ($nativeReady) {
            $env:PATH = $nativeExecutableDirectory + [IO.Path]::PathSeparator + $env:PATH
        }
        if ($sharedTestExecutables.ContainsKey('finding_plans')) {
            $env:SS_AI_FINDING_TEST_EXECUTABLE = $sharedTestExecutables['finding_plans']
            $env:SS_AI_AUDIT_TEST_EXECUTABLE = $sharedTestExecutables['audit']
            $env:SS_AI_REVIEW_WORK_TEST_EXECUTABLE = $sharedTestExecutables['review_work']
        }
        if ($sharedTestExecutables.ContainsKey('worker_input')) {
            $env:SS_AI_WORKER_INPUT_TEST_EXECUTABLE = $sharedTestExecutables['worker_input']
        }

        $result = Invoke-Pester -Configuration $configuration
    } finally {
        $env:PATH = $originalPath
        $env:SS_AI_FINDING_TEST_EXECUTABLE = $originalFindingTestExecutable
        $env:SS_AI_AUDIT_TEST_EXECUTABLE = $originalAuditTestExecutable
        $env:SS_AI_REVIEW_WORK_TEST_EXECUTABLE = $originalReviewWorkTestExecutable
        $env:SS_AI_WORKER_INPUT_TEST_EXECUTABLE = $originalWorkerInputTestExecutable
    }
    $failed = $failed -or $result.Result -ne 'Passed'
    } finally {
        if ($nativeBuildRoot -and (Test-Path -LiteralPath $nativeBuildRoot)) {
            Remove-Item -LiteralPath $nativeBuildRoot -Recurse -Force
        }
    }
}

if ($Suite -in @('All', 'Rust')) {
    if (-not (Get-Command cargo -CommandType Application -ErrorAction SilentlyContinue)) {
        throw 'Cargo is required on PATH. See packages\ss-ai\README.md for build prerequisites.'
    }

    Push-Location -LiteralPath (Split-Path -Parent $PSScriptRoot)
    try {
        Invoke-TestPhase -Name 'Clippy' -Action {
            & cargo clippy --workspace --all-targets --all-features --locked -- -D warnings
            if ($LASTEXITCODE -ne 0) {
                $script:failed = $true
            }
        }

        Invoke-TestPhase -Name 'Rust tests' -Action {
            $cargoArguments = [Collections.Generic.List[string]]@(
                'test', '--workspace', '--all-features', '--locked', '--no-fail-fast'
            )
            foreach ($target in $RustTest) {
                if ($target) {
                    $cargoArguments.Add('--test')
                    $cargoArguments.Add($target)
                }
            }
            if ($RustFilter) {
                $cargoArguments.Add('--')
                $cargoArguments.Add($RustFilter)
            }
            & cargo @cargoArguments
            if ($LASTEXITCODE -ne 0) {
                $script:failed = $true
            }
        }
    } finally {
        Pop-Location
    }
}

if ($failed) {
    exit 1
}
exit 0
