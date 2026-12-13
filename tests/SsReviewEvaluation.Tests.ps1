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

    It 'forwards the precursor <Task> task selector exactly' -ForEach @(
        @{ Task = 'precursor-filter-path-pruning'; Workflow = 'evals\ss-review\workers.eval.yaml' }
        @{ Task = 'precursor-filter-content-pruning'; Workflow = 'evals\ss-review\workers.eval.yaml' }
        @{ Task = 'precursor-filter-content-inclusion'; Workflow = 'evals\ss-review\workers.eval.yaml' }
        @{ Task = 'precursor-matrix-to-review-dispatch'; Workflow = 'evals\ss-review\workflow.eval.yaml' }
        @{ Task = 'precursor-refill-at-16-limit'; Workflow = 'evals\ss-review\workflow.eval.yaml' }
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
