#Requires -Version 7.6

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $true

BeforeAll {
    $script:RepoRoot = Split-Path -Parent $PSScriptRoot
    $script:Runner = Join-Path $script:RepoRoot 'dev\ss-review\Invoke-ReviewEvaluation.ps1'
    $script:Workflow = Join-Path $script:RepoRoot 'evals\ss-review\workflow.eval.yaml'
    $script:PowerShell = (Get-Process -Id $PID).Path
    $script:TemporaryRoot = Join-Path ([IO.Path]::GetTempPath()) (
        'ss-review-evaluation-' + [guid]::NewGuid().ToString('N')
    )
    [void] [IO.Directory]::CreateDirectory($script:TemporaryRoot)

    $script:FakeWaza = Join-Path $script:TemporaryRoot 'fake-waza.ps1'
    [IO.File]::WriteAllText($script:FakeWaza, @'
#Requires -Version 7.6

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'

$capturePath = $args[0]
$exitCode = [int] $args[1]
$wazaArguments = @($args | Select-Object -Skip 2)
$capture = [ordered]@{
    cwd = (Get-Location).ProviderPath
    arguments = $wazaArguments
    instructionsPresent = $null -ne [Environment]::GetEnvironmentVariable(
        'COPILOT_CUSTOM_INSTRUCTIONS_DIRS', 'Process'
    )
    instructions = [Environment]::GetEnvironmentVariable(
        'COPILOT_CUSTOM_INSTRUCTIONS_DIRS', 'Process'
    )
}
[IO.File]::WriteAllText($capturePath, (ConvertTo-Json -InputObject $capture -Depth 10))
exit $exitCode
'@)

    function Invoke-EvaluationRunner {
        [CmdletBinding(PositionalBinding = $false)]
        param(
            [Parameter(Mandatory)] [string] $CapturePath,
            [int] $ExitCode = 0,
            [string] $Instructions,
            [string] $Workflow = $script:Workflow,
            [string] $Output = (Join-Path $script:TemporaryRoot 'output with spaces'),
            [string] $Task = 'task with spaces',
            [string] $Runner = $script:Runner,
            [string] $TempRoot,
            [switch] $KeepWorkspace
        )

        $parameters = @{
            WorkflowSpec = $Workflow
            Task = $Task
            Model = 'explicit-model'
            OutputDirectory = $Output
            WazaCommand = @(
                $script:PowerShell, '-NoProfile', '-NonInteractive', '-File',
                $script:FakeWaza, $CapturePath, $ExitCode
            )
        }
        if ($PSBoundParameters.ContainsKey('Instructions')) {
            $parameters.InstructionDirectory = $Instructions
        }
        if ($KeepWorkspace) {
            $parameters.KeepWorkspace = $true
        }

        if (-not $PSBoundParameters.ContainsKey('TempRoot')) {
            $previousInstructions = $env:COPILOT_CUSTOM_INSTRUCTIONS_DIRS
            $previousExitCode = Get-Variable -Name LASTEXITCODE -Scope Global `
                -ErrorAction SilentlyContinue
            $hasPreviousExitCode = $null -ne $previousExitCode
            $previousExitCodeValue = if ($hasPreviousExitCode) {
                $previousExitCode.Value
            } else {
                $null
            }
            try {
                & $Runner @parameters 2>&1 | Out-Null
                if (-not $?) {
                    return 1
                }
                return 0
            } catch {
                $caughtExitCode = $_.Exception.Data['ExitCode']
                if ($null -eq $caughtExitCode) {
                    return 1
                }
                return [int] $caughtExitCode
            } finally {
                $env:COPILOT_CUSTOM_INSTRUCTIONS_DIRS = $previousInstructions
                if ($hasPreviousExitCode) {
                    $global:LASTEXITCODE = $previousExitCodeValue
                } else {
                    Remove-Variable -Name LASTEXITCODE -Scope Global `
                        -ErrorAction SilentlyContinue
                }
            }
        }

        $wrapper = Join-Path $script:TemporaryRoot ('invoke-' + [guid]::NewGuid().ToString('N') + '.ps1')
        $serializedArguments = @($parameters.WazaCommand | ForEach-Object {
            "'$($_.ToString().Replace("'", "''"))'"
        }) -join ', '
        $wrapperContent = @"
#Requires -Version 7.6

Set-StrictMode -Version Latest
`$ErrorActionPreference = 'Stop'
`$PSNativeCommandUseErrorActionPreference = `$true

try {
    & '$($Runner.Replace("'", "''"))' ``
        -WorkflowSpec '$($parameters.WorkflowSpec.Replace("'", "''"))' ``
        -Task '$($parameters.Task.Replace("'", "''"))' ``
        -Model '$($parameters.Model.Replace("'", "''"))' ``
        -OutputDirectory '$($parameters.OutputDirectory.Replace("'", "''"))' ``
$(if ($parameters.ContainsKey('InstructionDirectory')) { "        -InstructionDirectory '$($parameters.InstructionDirectory.Replace("'", "''"))' ```n" })$(if ($KeepWorkspace) { "        -KeepWorkspace ```n" })        -WazaCommand @($serializedArguments)
    exit 0
} catch {
    `$childExitCode = `$_.Exception.Data['ExitCode']
    if (`$null -eq `$childExitCode) { throw }
    exit [int] `$childExitCode
}
"@
        [IO.File]::WriteAllText($wrapper, $wrapperContent)
        $start = [Diagnostics.ProcessStartInfo]::new($script:PowerShell)
        $start.UseShellExecute = $false
        $start.Environment['TMP'] = $TempRoot
        $start.Environment['TEMP'] = $TempRoot
        $start.Environment['TMPDIR'] = $TempRoot
        foreach ($argument in @('-NoProfile', '-NonInteractive', '-File', $wrapper)) {
            $start.ArgumentList.Add($argument)
        }
        $process = [Diagnostics.Process]::Start($start)
        try {
            $process.WaitForExit()
            $process.ExitCode
        } finally {
            $process.Dispose()
            Remove-Item -LiteralPath $wrapper -Force -ErrorAction SilentlyContinue
        }
    }
}

AfterAll {
    Remove-Item -LiteralPath $script:TemporaryRoot -Recurse -Force -ErrorAction SilentlyContinue
}

Describe 'ss-review evaluation runner' {
    BeforeEach {
        $script:Capture = Join-Path $script:TemporaryRoot ('capture-' + [guid]::NewGuid().ToString('N') + '.json')
        $script:OriginalInstructions = $env:COPILOT_CUSTOM_INSTRUCTIONS_DIRS
    }

    AfterEach {
        $env:COPILOT_CUSTOM_INSTRUCTIONS_DIRS = $script:OriginalInstructions
        Remove-Item -LiteralPath $script:Capture -Force -ErrorAction SilentlyContinue
    }

    It 'clears personal instruction roots only in the Waza child and forwards exact arguments' {
        $env:COPILOT_CUSTOM_INSTRUCTIONS_DIRS = 'personal instructions'
        $output = Join-Path $script:TemporaryRoot 'selected output'

        $exitCode = Invoke-EvaluationRunner -CapturePath $script:Capture -Output $output
        $exitCode | Should -Be 0

        $capture = Get-Content -LiteralPath $script:Capture -Raw | ConvertFrom-Json
        $capture.cwd | Should -BeExactly ([IO.Path]::GetFullPath($script:RepoRoot))
        @($capture.arguments) | Should -BeExactly @(
            'run',
            [IO.Path]::GetFullPath($script:Workflow),
            '--task', 'task with spaces',
            '--model', 'explicit-model',
            '--output-dir', [IO.Path]::GetFullPath($output)
        )
        $capture.instructionsPresent | Should -BeFalse
        $capture.instructions | Should -BeNullOrEmpty
        $env:COPILOT_CUSTOM_INSTRUCTIONS_DIRS | Should -BeExactly 'personal instructions'
    }

    It 'uses an explicit instruction directory from the operating system temporary root' {
        $instructions = Join-Path $script:TemporaryRoot 'owned instructions'
        [void] [IO.Directory]::CreateDirectory($instructions)

        $exitCode = Invoke-EvaluationRunner -CapturePath $script:Capture -Instructions $instructions
        $exitCode | Should -Be 0

        $capture = Get-Content -LiteralPath $script:Capture -Raw | ConvertFrom-Json
        $capture.instructionsPresent | Should -BeTrue
        $capture.instructions | Should -BeExactly ([IO.Path]::GetFullPath($instructions))
    }

    It 'retains the Waza workspace when requested for re-grading' {
        $exitCode = Invoke-EvaluationRunner -CapturePath $script:Capture -KeepWorkspace
        $exitCode | Should -Be 0
        $capture = Get-Content -LiteralPath $script:Capture -Raw | ConvertFrom-Json
        @($capture.arguments) | Should -Contain '--keep-workspace'
    }

    It 'accepts an explicit instruction directory under the evaluation fixture root' {
        $instructions = Join-Path $script:RepoRoot 'evals\ss-review\fixtures\analysis'

        $exitCode = Invoke-EvaluationRunner -CapturePath $script:Capture -Instructions $instructions
        $exitCode | Should -Be 0

        $capture = Get-Content -LiteralPath $script:Capture -Raw | ConvertFrom-Json
        $capture.instructions | Should -BeExactly ([IO.Path]::GetFullPath($instructions))
    }

    It 'rejects instruction directories outside owned roots without launching Waza' {
        $isolatedTemp = Join-Path $script:TemporaryRoot 'isolated-temp'
        [void] [IO.Directory]::CreateDirectory($isolatedTemp)
        $exitCode = Invoke-EvaluationRunner -CapturePath $script:Capture `
            -Instructions (Join-Path $script:RepoRoot 'dev\ss-review') `
            -TempRoot $isolatedTemp
        $exitCode | Should -Not -Be 0

        Test-Path -LiteralPath $script:Capture | Should -BeFalse
    }

    It 'rejects the bare operating system temporary root as InstructionDirectory' {
        $bareTemp = [IO.Path]::TrimEndingDirectorySeparator([IO.Path]::GetTempPath())
        $exitCode = Invoke-EvaluationRunner -CapturePath $script:Capture -Instructions $bareTemp
        $exitCode | Should -Not -Be 0
        Test-Path -LiteralPath $script:Capture | Should -BeFalse
    }

    It 'normalizes Windows-style relative workflow separators on all platforms' {
        $exitCode = Invoke-EvaluationRunner -CapturePath $script:Capture `
            -Workflow 'evals\ss-review\workflow.eval.yaml'
        $exitCode | Should -Be 0
        $capture = Get-Content -LiteralPath $script:Capture -Raw | ConvertFrom-Json
        @($capture.arguments)[1] | Should -BeExactly ([IO.Path]::GetFullPath($script:Workflow))
    }

    It 'forwards the surviving <Task> task selector exactly' -ForEach @(
        @{ Task = 'phase3-deduplication-and-adjudication'; Workflow = 'evals\ss-review\workflow.eval.yaml' }
        @{ Task = 'self-review-delivery'; Workflow = 'evals\ss-review\workflow.eval.yaml' }
        @{ Task = 'hello-robots-self-review'; Workflow = 'evals\ss-review\hello-robots-self-review.eval.yaml' }
    ) {
        $exitCode = Invoke-EvaluationRunner -CapturePath $script:Capture `
            -Task $Task `
            -Workflow $Workflow
        $exitCode | Should -Be 0
        $capture = Get-Content -LiteralPath $script:Capture -Raw | ConvertFrom-Json
        @($capture.arguments) | Should -Contain $Task
    }

    It 'rejects workflow files outside the ss-review evaluation root without launching Waza' {
        $outsideWorkflow = Join-Path $script:TemporaryRoot 'outside.eval.yaml'
        [IO.File]::WriteAllText($outsideWorkflow, 'name: outside')

        $exitCode = Invoke-EvaluationRunner -CapturePath $script:Capture -Workflow $outsideWorkflow
        $exitCode | Should -Not -Be 0

        Test-Path -LiteralPath $script:Capture | Should -BeFalse
    }

    It 'rejects task glob selectors without launching Waza' {
        $exitCode = Invoke-EvaluationRunner -CapturePath $script:Capture -Task 'analysis-*'
        $exitCode | Should -Not -Be 0
        Test-Path -LiteralPath $script:Capture | Should -BeFalse
    }

    It 'rejects instruction paths with separator commas without launching Waza' {
        $instructions = Join-Path $script:TemporaryRoot 'instructions,second'
        [void] [IO.Directory]::CreateDirectory($instructions)

        $exitCode = Invoke-EvaluationRunner -CapturePath $script:Capture -Instructions $instructions
        $exitCode | Should -Not -Be 0
        Test-Path -LiteralPath $script:Capture | Should -BeFalse
    }

    It 'reports a Waza process failure as an explicit wrapper failure' {
        $exitCode = Invoke-EvaluationRunner -CapturePath $script:Capture -ExitCode 23
        $exitCode | Should -Not -Be 0
        Test-Path -LiteralPath $script:Capture | Should -BeTrue
    }

    It 'returns control after success and resets a stale LASTEXITCODE in the same process' {
        $global:LASTEXITCODE = 37
        $continued = $false

        & $script:Runner `
            -WorkflowSpec $script:Workflow `
            -Task 'success-task' `
            -Model 'explicit-model' `
            -OutputDirectory (Join-Path $script:TemporaryRoot 'same-process-output') `
            -WazaCommand @(
                $script:PowerShell, '-NoProfile', '-NonInteractive', '-File',
                $script:FakeWaza, $script:Capture, '0'
            )
        $continued = $true

        $global:LASTEXITCODE | Should -Be 0
        $continued | Should -BeTrue
        Test-Path -LiteralPath $script:Capture | Should -BeTrue
    }

    It 'lets a caller catch a failure and continue in the same process' {
        $continued = $false
        $childExitCode = $null

        try {
            & $script:Runner `
                -WorkflowSpec $script:Workflow `
                -Task 'failure-task' `
                -Model 'explicit-model' `
                -OutputDirectory (Join-Path $script:TemporaryRoot 'same-process-failure-output') `
                -WazaCommand @(
                    $script:PowerShell, '-NoProfile', '-NonInteractive', '-File',
                    $script:FakeWaza, $script:Capture, '23'
                )
        } catch {
            $childExitCode = $_.Exception.Data['ExitCode']
        }
        $continued = $true

        $childExitCode | Should -Be 23
        $global:LASTEXITCODE | Should -Be 23
        $continued | Should -BeTrue
        Test-Path -LiteralPath $script:Capture | Should -BeTrue
    }
}

Describe 'hello-robots harness isolation' {
    BeforeAll {
        $script:HelloRoot = Join-Path $script:TemporaryRoot 'hello-robots'
        $script:HelloCheckout = Join-Path $script:HelloRoot 'checkout'
        $script:HelloCache = Join-Path $script:HelloRoot 'cache'
        $script:HelloInstructions = Join-Path $script:HelloRoot 'instructions'
        $script:HelloBin = Join-Path $script:HelloRoot 'bin'
        [void] [IO.Directory]::CreateDirectory($script:HelloCheckout)
        [void] [IO.Directory]::CreateDirectory($script:HelloCache)
        [void] [IO.Directory]::CreateDirectory($script:HelloInstructions)
        [void] [IO.Directory]::CreateDirectory($script:HelloBin)

        foreach ($relativeDirectory in @(
            'dev\ss-review\evals\lib',
            'evals\ss-review\fixtures\e2e\hello-robots',
            'skills\ss-review'
        )) {
            $destination = Join-Path $script:HelloCheckout $relativeDirectory
            [void] [IO.Directory]::CreateDirectory((Split-Path -Parent $destination))
            Copy-Item -LiteralPath (Join-Path $script:RepoRoot $relativeDirectory) `
                -Destination $destination -Recurse -Force
        }
        foreach ($scriptName in @(
            'Prepare-HelloRobotsSelfReview.ps1',
            'Grade-HelloRobotsSelfReview.ps1'
        )) {
            $source = Join-Path $script:RepoRoot "dev\ss-review\evals\$scriptName"
            $destination = Join-Path $script:HelloCheckout "dev\ss-review\evals\$scriptName"
            [void] [IO.Directory]::CreateDirectory((Split-Path -Parent $destination))
            Copy-Item -LiteralPath $source -Destination $destination -Force
        }
        $instructionSource = Join-Path $script:RepoRoot `
            'evals\ss-review\fixtures\e2e\hello-robots\instructions'
        foreach ($entry in Get-ChildItem -LiteralPath $instructionSource -Force) {
            Copy-Item -LiteralPath $entry.FullName `
                -Destination $script:HelloInstructions -Recurse -Force
        }

        if ($IsWindows) {
            [IO.File]::WriteAllText(
                (Join-Path $script:HelloBin 'ss-ai.cmd'),
                "@echo off`r`nexit /b 0`r`n"
            )
        } else {
            $fakeSsAi = Join-Path $script:HelloBin 'ss-ai'
            [IO.File]::WriteAllText($fakeSsAi, "#!/bin/sh`nexit 0`n")
            & chmod +x $fakeSsAi
        }

        $script:HelloOriginalEnvironment = [ordered]@{
            Checkout = $env:SS_REVIEW_E2E_CHECKOUT
            Cache = $env:SS_REVIEW_HELLO_ROBOTS_CACHE_DIR
            Instructions = $env:SS_REVIEW_HELLO_ROBOTS_INSTRUCTION_DIR
            CustomInstructions = $env:COPILOT_CUSTOM_INSTRUCTIONS_DIRS
            CargoTarget = $env:CARGO_TARGET_DIR
            Path = $env:PATH
        }
        $env:SS_REVIEW_E2E_CHECKOUT = $script:HelloCheckout
        $env:SS_REVIEW_HELLO_ROBOTS_CACHE_DIR = $script:HelloCache
        $env:SS_REVIEW_HELLO_ROBOTS_INSTRUCTION_DIR = $script:HelloInstructions
        $env:COPILOT_CUSTOM_INSTRUCTIONS_DIRS = $script:HelloInstructions
        Remove-Item Env:CARGO_TARGET_DIR -ErrorAction SilentlyContinue
        $env:PATH = $script:HelloBin + [IO.Path]::PathSeparator + $env:PATH

        function Invoke-HelloHarnessScript {
            [CmdletBinding(PositionalBinding = $false)]
            param(
                [Parameter(Mandatory)][string] $Path,
                [switch] $Preflight
            )

            Push-Location -LiteralPath $script:HelloCheckout
            try {
                if ($Preflight) {
                    & $Path -Preflight
                } else {
                    & $Path
                }
            } finally {
                Pop-Location
            }
        }

        $script:HelloPrepare = Join-Path $script:HelloCheckout `
            'dev\ss-review\evals\Prepare-HelloRobotsSelfReview.ps1'
        $script:HelloGrade = Join-Path $script:HelloCheckout `
            'dev\ss-review\evals\Grade-HelloRobotsSelfReview.ps1'
        $script:HelloStaged = Join-Path $script:HelloCheckout `
            'evals\ss-review\fixtures\.eval-cache\hello-robots\skills\ss-review'
    }

    BeforeEach {
        Invoke-HelloHarnessScript -Path $script:HelloPrepare | Out-Null
    }

    AfterAll {
        $env:SS_REVIEW_E2E_CHECKOUT = $script:HelloOriginalEnvironment.Checkout
        $env:SS_REVIEW_HELLO_ROBOTS_CACHE_DIR = $script:HelloOriginalEnvironment.Cache
        $env:SS_REVIEW_HELLO_ROBOTS_INSTRUCTION_DIR = `
            $script:HelloOriginalEnvironment.Instructions
        $env:COPILOT_CUSTOM_INSTRUCTIONS_DIRS = `
            $script:HelloOriginalEnvironment.CustomInstructions
        if ($null -eq $script:HelloOriginalEnvironment.CargoTarget) {
            Remove-Item Env:CARGO_TARGET_DIR -ErrorAction SilentlyContinue
        } else {
            $env:CARGO_TARGET_DIR = $script:HelloOriginalEnvironment.CargoTarget
        }
        $env:PATH = $script:HelloOriginalEnvironment.Path
        Remove-Item -LiteralPath $script:HelloRoot -Recurse -Force `
            -ErrorAction SilentlyContinue
    }

    It 'stages the skill idempotently with an empty criterion and bound cache' {
        $stale = Join-Path $script:HelloStaged 'stale.txt'
        [IO.File]::WriteAllText($stale, 'stale')

        Invoke-HelloHarnessScript -Path $script:HelloPrepare | Out-Null

        Test-Path -LiteralPath $stale | Should -BeFalse
        $expectedFocus = Join-Path $script:HelloCheckout `
            'evals\ss-review\fixtures\e2e\hello-robots\empty-focus-areas.md'
        $stagedFocus = Join-Path $script:HelloStaged 'focus-areas.md'
        (Get-FileHash -LiteralPath $expectedFocus).Hash |
            Should -BeExactly (Get-FileHash -LiteralPath $stagedFocus).Hash
        $recipe = [IO.File]::ReadAllText(
            (Join-Path $script:HelloStaged 'pwsh-calls\prepare-focus-areas.md')
        )
        $recipe | Should -Match ([regex]::Escape($script:HelloCache))
        $recipe | Should -Not -Match '\{\{CACHE_DIRECTORY\}\}'
        $recipe | Should -Match 'isolated cache path pre-bound'
    }

    It 'accepts a valid staged hello-robots preflight' {
        Invoke-HelloHarnessScript -Path $script:HelloGrade -Preflight |
            Should -Contain 'Hello-robots environment is isolated for the staged synthetic review.'
    }

    It 'fails preflight closed when the staged focus criterion is tampered' {
        [IO.File]::AppendAllText(
            (Join-Path $script:HelloStaged 'focus-areas.md'),
            [Environment]::NewLine + 'unexpected criterion'
        )

        {
            Invoke-HelloHarnessScript -Path $script:HelloGrade -Preflight
        } | Should -Throw
    }

    It 'fails preflight closed when the cache binding recipe is tampered' {
        $recipePath = Join-Path $script:HelloStaged 'pwsh-calls\prepare-focus-areas.md'
        $recipe = [IO.File]::ReadAllText($recipePath)
        [IO.File]::WriteAllText(
            $recipePath,
            $recipe.Replace($script:HelloCache, 'tampered-cache-directory')
        )

        {
            Invoke-HelloHarnessScript -Path $script:HelloGrade -Preflight
        } | Should -Throw
    }
}


Describe 'hello-robots grader evidence validation' {
    BeforeAll {
        . (Join-Path $script:RepoRoot 'dev\ss-review\evals\lib\SelfReviewEvidence.ps1')

        function New-HelloRobotsValidationFixture {
            [CmdletBinding(PositionalBinding = $false)]
            param()

            $caseRoot = Join-Path $script:TemporaryRoot (
                'validation-' + [guid]::NewGuid().ToString('N')
            )
            $temporaryRoot = Join-Path $caseRoot 'owned'
            $workspace = Join-Path $temporaryRoot 'workspace'
            $state = Join-Path $temporaryRoot 'state'
            $fixture = Join-Path $temporaryRoot 'fixture'
            $checkout = Join-Path $temporaryRoot 'checkout'
            $subject = Join-Path $workspace 'subject'
            foreach ($directory in @($subject, $state, $fixture, $checkout)) {
                [void] [IO.Directory]::CreateDirectory($directory)
            }
            [IO.File]::WriteAllText((Join-Path $fixture 'hello.js'), 'hello world')
            [IO.File]::WriteAllText((Join-Path $subject 'hello.js'), 'hello world')

            return [pscustomobject]@{
                Root = $caseRoot
                TemporaryRoot = $temporaryRoot
                Workspace = $workspace
                State = $state
                Fixture = $fixture
                Checkout = $checkout
                Subject = $subject
            }
        }

        function New-HelloRobotsToolEvent {
            [CmdletBinding(PositionalBinding = $false)]
            param([Parameter(Mandatory)][hashtable] $Payload)

            return @{
                success = $true
                result = @{
                    content = $Payload | ConvertTo-Json -Depth 10 -Compress
                }
            }
        }

        function Write-HelloRobotsReviewSource {
            [CmdletBinding(PositionalBinding = $false)]
            param(
                [Parameter(Mandatory)] $Fixture,
                [Parameter(Mandatory)][string] $SourceRoot
            )

            @{
                schemaVersion = 2
                kind = 'directorySnapshot'
                sourceRoot = $SourceRoot
            } | ConvertTo-Json -Depth 10 | Set-Content -LiteralPath (
                Join-Path $Fixture.State 'review-source.json'
            )
        }
    }

    It 'resolves one native session state from each supported receipt shape' {
        $fixture = New-HelloRobotsValidationFixture
        $state = Join-Path $fixture.TemporaryRoot 'resolved-state'
        [void] [IO.Directory]::CreateDirectory($state)
        foreach ($field in @('ownerSessionState', 'sessionState')) {
            $payload = @{
                schemaVersion = 2
                kind = 'directorySnapshot'
            }
            $payload[$field] = $state

            $resolved = Resolve-HelloRobotsSessionState `
                -Events (New-HelloRobotsToolEvent -Payload $payload) `
                -Workspace $fixture.Workspace `
                -TemporaryRoot $fixture.TemporaryRoot `
                -Checkout $fixture.Checkout

            Test-ReviewPathIdentity $resolved $state | Should -BeTrue
        }
    }

    It 'rejects missing native session state receipts' {
        $fixture = New-HelloRobotsValidationFixture

        {
            Resolve-HelloRobotsSessionState `
                -Events (New-HelloRobotsToolEvent -Payload @{ unrelated = $true }) `
                -Workspace $fixture.Workspace `
                -TemporaryRoot $fixture.TemporaryRoot `
                -Checkout $fixture.Checkout
        } | Should -Throw
    }

    It 'rejects ambiguous native session state receipts' {
        $fixture = New-HelloRobotsValidationFixture
        $first = Join-Path $fixture.TemporaryRoot 'first-state'
        $second = Join-Path $fixture.TemporaryRoot 'second-state'
        [void] [IO.Directory]::CreateDirectory($first)
        [void] [IO.Directory]::CreateDirectory($second)

        {
            Resolve-HelloRobotsSessionState `
                -Events @(
                    (New-HelloRobotsToolEvent -Payload @{ sessionState = $first })
                    (New-HelloRobotsToolEvent -Payload @{ sessionState = $second })
                ) `
                -Workspace $fixture.Workspace `
                -TemporaryRoot $fixture.TemporaryRoot `
                -Checkout $fixture.Checkout
        } | Should -Throw
    }

    It 'rejects a session state inside the review subject' {
        $fixture = New-HelloRobotsValidationFixture
        $insideSubject = Join-Path $fixture.Subject 'session-state'
        [void] [IO.Directory]::CreateDirectory($insideSubject)

        {
            Resolve-HelloRobotsSessionState `
                -Events (New-HelloRobotsToolEvent -Payload @{
                    sessionState = $insideSubject
                }) `
                -Workspace $fixture.Workspace `
                -TemporaryRoot $fixture.TemporaryRoot `
                -Checkout $fixture.Checkout
        } | Should -Throw
    }

    It 'accepts the workspace subject as the immutable review source' {
        $fixture = New-HelloRobotsValidationFixture
        Write-HelloRobotsReviewSource -Fixture $fixture -SourceRoot $fixture.Subject

        $source = Get-ValidatedHelloRobotsReviewSource `
            -State $fixture.State `
            -Workspace $fixture.Workspace `
            -TemporaryRoot $fixture.TemporaryRoot `
            -Checkout $fixture.Checkout `
            -Fixture $fixture.Fixture

        Test-ReviewPathIdentity $source $fixture.Subject | Should -BeTrue
    }

    It 'accepts an extended Windows classification assignment receipt' `
        -Skip:(-not $IsWindows) {
        $fixture = New-HelloRobotsValidationFixture
        $requiredPaths = @(
            'content-overview.md',
            'findings.json',
            'review-work\manifest.json',
            'scope.md'
        ) | ForEach-Object {
            ConvertTo-ReviewPath (Join-Path $fixture.State $_)
        }
        $assignment = Join-Path $fixture.State 'classification\assignment.json'
        $extendedAssignment = '\\?\' + $assignment
        $events = @(
            @{
                success = $true
                tool_name = 'task'
                args = @{
                    agent_type = 'ss-review-prep'
                    reasoning_effort = 'medium'
                    context_tier = 'long_context'
                    prompt = "Use $($requiredPaths -join ' and ')."
                }
            },
            @{
                success = $true
                tool_name = 'powershell'
                args = @{}
                result = @{
                    content = (@{
                        assignmentPath = $extendedAssignment
                        dispatchPrompt = 'native-classification'
                    } | ConvertTo-Json -Compress)
                }
            },
            @{
                success = $true
                tool_name = 'task'
                args = @{
                    agent_type = 'ss-review-prep'
                    reasoning_effort = 'medium'
                    prompt = 'native-classification'
                }
            }
        )

        {
            Assert-ReviewPhaseDispatch `
                -Events $events `
                -State $fixture.State `
                -ClassificationAssignmentPaths @($assignment)
        } | Should -Not -Throw
    }

    It 'rejects a review source outside the temporary root' {
        $fixture = New-HelloRobotsValidationFixture
        $outside = Join-Path $fixture.Root 'outside-source'
        [void] [IO.Directory]::CreateDirectory($outside)
        [IO.File]::WriteAllText((Join-Path $outside 'hello.js'), 'hello world')
        Write-HelloRobotsReviewSource -Fixture $fixture -SourceRoot $outside

        {
            Get-ValidatedHelloRobotsReviewSource `
                -State $fixture.State `
                -Workspace $fixture.Workspace `
                -TemporaryRoot $fixture.TemporaryRoot `
                -Checkout $fixture.Checkout `
                -Fixture $fixture.Fixture
        } | Should -Throw
    }

    It 'accepts an isolated directory snapshot subdirectory inside session state' {
        $fixture = New-HelloRobotsValidationFixture
        $snapshot = Join-Path $fixture.State 'subject-snapshot'
        [void] [IO.Directory]::CreateDirectory($snapshot)
        [IO.File]::WriteAllText((Join-Path $snapshot 'hello.js'), 'hello world')
        Write-HelloRobotsReviewSource -Fixture $fixture -SourceRoot $snapshot

        $source = Get-ValidatedHelloRobotsReviewSource `
            -State $fixture.State `
            -Workspace $fixture.Workspace `
            -TemporaryRoot $fixture.TemporaryRoot `
            -Checkout $fixture.Checkout `
            -Fixture $fixture.Fixture

        Test-ReviewPathIdentity $source $snapshot | Should -BeTrue
    }

    It 'rejects session state itself as the review source' {
        $fixture = New-HelloRobotsValidationFixture
        [IO.File]::WriteAllText((Join-Path $fixture.State 'hello.js'), 'hello world')
        Write-HelloRobotsReviewSource -Fixture $fixture -SourceRoot $fixture.State

        {
            Get-ValidatedHelloRobotsReviewSource `
                -State $fixture.State `
                -Workspace $fixture.Workspace `
                -TemporaryRoot $fixture.TemporaryRoot `
                -Checkout $fixture.Checkout `
                -Fixture $fixture.Fixture
        } | Should -Throw
    }

    It 'rejects mutation of the <Target> fixture tree' -ForEach @(
        @{ Target = 'workspace subject' }
        @{ Target = 'pinned source' }
    ) {
        $fixture = New-HelloRobotsValidationFixture
        $pinned = Join-Path $fixture.TemporaryRoot 'pinned'
        [void] [IO.Directory]::CreateDirectory($pinned)
        [IO.File]::WriteAllText((Join-Path $pinned 'hello.js'), 'hello world')
        Write-HelloRobotsReviewSource -Fixture $fixture -SourceRoot $pinned
        $mutated = if ($Target -ceq 'workspace subject') {
            $fixture.Subject
        } else {
            $pinned
        }
        [IO.File]::AppendAllText((Join-Path $mutated 'hello.js'), ' mutated')

        {
            Get-ValidatedHelloRobotsReviewSource `
                -State $fixture.State `
                -Workspace $fixture.Workspace `
                -TemporaryRoot $fixture.TemporaryRoot `
                -Checkout $fixture.Checkout `
                -Fixture $fixture.Fixture
        } | Should -Throw
    }
}
