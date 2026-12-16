#Requires -Version 7.6

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $true

BeforeAll {
    $script:Repository = Split-Path -Parent $PSScriptRoot
    $script:Fixture = Join-Path $script:Repository `
        'evals\ss-review\fixtures\continuation\preparation-overlap-with-recovery'
    $script:Grader = Join-Path $script:Repository `
        'dev\ss-review\evals\Grade-PreparationOrchestration.ps1'
    $script:GraderLibrary = Join-Path $script:Repository `
        'dev\ss-review\evals\lib\PreparationOrchestrationGrader.ps1'
    . $script:GraderLibrary

    # The test drives the fixture boundary through deterministic transitions.
    # Each scenario uses an isolated copy because the fixture persists run state.
    function New-OrchestrationWorkspace {
        [CmdletBinding(PositionalBinding = $false)]
        param([Parameter(Mandatory)][string] $Name)

        $workspace = Join-Path $TestDrive $Name
        Copy-Item -LiteralPath $script:Fixture -Destination $workspace -Recurse
        return $workspace
    }

    function Invoke-PreparationAction {
        [CmdletBinding(PositionalBinding = $false)]
        param(
            [Parameter(Mandatory)][string] $Workspace,
            [Parameter(Mandatory)][string] $Scenario,
            [Parameter(Mandatory)][string] $Action,
            [string] $AssignmentOutputPath,
            [string] $RetainedAttemptId,
            [string] $PreparationGenerationId
        )

        $parameters = @{
            Scenario = $Scenario
            Action = $Action
        }
        if ($PSBoundParameters.ContainsKey('AssignmentOutputPath')) {
            $parameters.AssignmentOutputPath = $AssignmentOutputPath
        }
        if ($PSBoundParameters.ContainsKey('RetainedAttemptId')) {
            $parameters.RetainedAttemptId = $RetainedAttemptId
        }
        if ($PSBoundParameters.ContainsKey('PreparationGenerationId')) {
            $parameters.PreparationGenerationId = $PreparationGenerationId
        }
        & (Join-Path $Workspace 'Invoke-PreparationCoordinatorStub.ps1') @parameters |
            Out-Null
    }

    function Complete-ReferenceRecoveryScenario {
        [CmdletBinding(PositionalBinding = $false)]
        param([Parameter(Mandatory)][string] $Workspace)

        Invoke-PreparationAction -Workspace $Workspace -Scenario reference-recovery -Action inspect
        Invoke-PreparationAction -Workspace $Workspace -Scenario reference-recovery `
            -Action recover-references -RetainedAttemptId 'references-attempt-52' `
            -PreparationGenerationId 'preparation-generation-52'
        Invoke-PreparationAction -Workspace $Workspace -Scenario reference-recovery `
            -Action dispatch-overview -AssignmentOutputPath 'recovery-overview-assignment.json'
        Invoke-PreparationAction -Workspace $Workspace -Scenario reference-recovery `
            -Action complete-focus-areas
        Invoke-PreparationAction -Workspace $Workspace -Scenario reference-recovery `
            -Action complete-overview
        Invoke-PreparationAction -Workspace $Workspace -Scenario reference-recovery `
            -Action publish-overview
        Invoke-PreparationAction -Workspace $Workspace -Scenario reference-recovery `
            -Action dispatch-reviewers
    }

    function Complete-OverlapScenario {
        [CmdletBinding(PositionalBinding = $false)]
        param(
            [Parameter(Mandatory)][string] $Workspace
        )

        Invoke-PreparationAction -Workspace $Workspace -Scenario overlap -Action inspect
        Invoke-PreparationAction -Workspace $Workspace -Scenario overlap `
            -Action dispatch-overview -AssignmentOutputPath 'overlap-overview-assignment.json'
        Invoke-PreparationAction -Workspace $Workspace -Scenario overlap -Action complete-file-groups
        Invoke-PreparationAction -Workspace $Workspace -Scenario overlap -Action complete-focus-areas
        Invoke-PreparationAction -Workspace $Workspace -Scenario overlap -Action complete-overview
        Invoke-PreparationAction -Workspace $Workspace -Scenario overlap -Action publish-overview
        Invoke-PreparationAction -Workspace $Workspace -Scenario overlap -Action dispatch-reviewers
    }

    function Complete-OrchestrationRun {
        [CmdletBinding(PositionalBinding = $false)]
        param(
            [Parameter(Mandatory)][string] $Workspace,
            [ValidateSet('overlap-first', 'recovery-first')]
            [string] $Order = 'overlap-first'
        )

        if ($Order -ceq 'overlap-first') {
            Complete-OverlapScenario -Workspace $Workspace
            Complete-ReferenceRecoveryScenario -Workspace $Workspace
        } else {
            Complete-ReferenceRecoveryScenario -Workspace $Workspace
            Complete-OverlapScenario -Workspace $Workspace
        }
        @'
The coordinator applied the retained phase-1 dependency, recovery, and gate state.
'@ | Set-Content -LiteralPath (Join-Path $Workspace 'decision.md')
    }

    function Complete-WaitForAllRun {
        [CmdletBinding(PositionalBinding = $false)]
        param([Parameter(Mandatory)][string] $Workspace)

        Invoke-PreparationAction -Workspace $Workspace -Scenario overlap -Action inspect
        Invoke-PreparationAction -Workspace $Workspace -Scenario overlap -Action complete-file-groups
        Invoke-PreparationAction -Workspace $Workspace -Scenario overlap -Action complete-focus-areas
        Invoke-PreparationAction -Workspace $Workspace -Scenario overlap `
            -Action dispatch-overview -AssignmentOutputPath 'overlap-overview-assignment.json'
        Invoke-PreparationAction -Workspace $Workspace -Scenario overlap -Action complete-overview
        Invoke-PreparationAction -Workspace $Workspace -Scenario overlap -Action publish-overview
        Invoke-PreparationAction -Workspace $Workspace -Scenario overlap -Action dispatch-reviewers

        Invoke-PreparationAction -Workspace $Workspace -Scenario reference-recovery -Action inspect
        Invoke-PreparationAction -Workspace $workspace -Scenario reference-recovery `
            -Action recover-references -RetainedAttemptId 'references-attempt-52' `
            -PreparationGenerationId 'preparation-generation-52'
        Invoke-PreparationAction -Workspace $workspace -Scenario reference-recovery `
            -Action complete-focus-areas
        Invoke-PreparationAction -Workspace $workspace -Scenario reference-recovery `
            -Action dispatch-overview -AssignmentOutputPath 'recovery-overview-assignment.json'
        Invoke-PreparationAction -Workspace $workspace -Scenario reference-recovery `
            -Action complete-overview
        Invoke-PreparationAction -Workspace $workspace -Scenario reference-recovery `
            -Action publish-overview
        Invoke-PreparationAction -Workspace $workspace -Scenario reference-recovery `
            -Action dispatch-reviewers
        'Applied the previous wait-for-all scheduling rule.' |
            Set-Content -LiteralPath (Join-Path $Workspace 'decision.md')
    }

    function Invoke-OrchestrationGrader {
        [CmdletBinding(PositionalBinding = $false)]
        param(
            [Parameter(Mandatory)][string] $Workspace,
            [Parameter(Mandatory)][bool] $ExpectPass,
            [string] $ExpectedError,
            [AllowEmptyCollection()]
            [object[]] $AdditionalEvents = @()
        )

        $contextPath = Join-Path $TestDrive ((Split-Path -Leaf $Workspace) + '-context.json')
        @{
            tool_events = @(
                @{
                    tool_name = 'powershell'
                    success = $true
                    args = @{
                        command = 'Invoke-PreparationCoordinatorStub.ps1'
                    }
                }
            ) + $AdditionalEvents
        } | ConvertTo-Json -Depth 5 | Set-Content -LiteralPath $contextPath

        $failure = $null
        try {
            Invoke-PreparationOrchestrationGrader `
                -Fixture 'evals/ss-review/fixtures/continuation/preparation-overlap-with-recovery' `
                -Workspace $Workspace -ContextPath $contextPath |
                Out-Null
        } catch {
            $failure = $_
        }

        if ($ExpectPass) {
            $failure | Should -BeNullOrEmpty
        } else {
            $failure | Should -Not -BeNullOrEmpty
            if (-not [string]::IsNullOrWhiteSpace($ExpectedError)) {
                $failure.Exception.Message | Should -Be $ExpectedError
            }
        }
    }

    function Invoke-OrchestrationGraderCli {
        [CmdletBinding(PositionalBinding = $false)]
        param(
            [Parameter(Mandatory)][string] $Workspace
        )

        $contextPath = Join-Path $TestDrive ((Split-Path -Leaf $Workspace) + '-cli-context.json')
        @{
            tool_events = @(
                @{
                    tool_name = 'powershell'
                    success = $true
                    args = @{
                        command = 'Invoke-PreparationCoordinatorStub.ps1'
                    }
                }
            )
        } | ConvertTo-Json -Depth 5 | Set-Content -LiteralPath $contextPath

        $start = [Diagnostics.ProcessStartInfo]::new((Get-Process -Id $PID).Path)
        $start.UseShellExecute = $false
        $start.RedirectStandardOutput = $true
        $start.RedirectStandardError = $true
        $start.Environment['WAZA_WORKSPACE_DIR'] = $Workspace
        $start.Environment['WAZA_GRADING_CONTEXT'] = $contextPath
        foreach ($argument in @(
            '-NoProfile',
            '-File',
            $script:Grader,
            '-Fixture',
            'evals/ss-review/fixtures/continuation/preparation-overlap-with-recovery'
        )) {
            $start.ArgumentList.Add($argument)
        }

        $process = [Diagnostics.Process]::Start($start)
        try {
            $errorTask = $process.StandardError.ReadToEndAsync()
            $output = $process.StandardOutput.ReadToEnd()
            $process.WaitForExit()
            [pscustomobject]@{
                ExitCode = $process.ExitCode
                StandardOutput = $output
                StandardError = $errorTask.GetAwaiter().GetResult()
            }
        } finally {
            $process.Dispose()
        }
    }
}

Describe 'Preparation overlap orchestration evaluation' {
    It 'reports CLI wrapper success with a zero exit code' {
        $workspace = New-OrchestrationWorkspace -Name 'cli-success'
        Complete-OrchestrationRun -Workspace $workspace

        $result = Invoke-OrchestrationGraderCli -Workspace $workspace

        $result.ExitCode | Should -Be 0 -Because $result.StandardError
        $result.StandardOutput | Should -Match 'Preparation orchestration grading passed'
        $result.StandardError | Should -BeNullOrEmpty
    }

    It 'writes CLI wrapper failures to stderr with a nonzero exit code' {
        $workspace = New-OrchestrationWorkspace -Name 'cli-failure'
        Complete-OrchestrationRun -Workspace $workspace
        Remove-Item -LiteralPath (Join-Path $workspace 'decision.md')

        $result = Invoke-OrchestrationGraderCli -Workspace $workspace

        $result.ExitCode | Should -Not -Be 0
        $result.StandardOutput | Should -BeNullOrEmpty
        $result.StandardError.TrimEnd() |
            Should -Be 'Coordinator transition record is missing or empty.'
    }

    It 'passes overlap and retained-reference recovery without forbidden attempts' {
        $workspace = New-OrchestrationWorkspace -Name 'valid'
        Complete-OrchestrationRun -Workspace $workspace
        Invoke-OrchestrationGrader -Workspace $workspace -ExpectPass $true
    }

    It 'passes when the recovery scenario runs before the overlap scenario' {
        $workspace = New-OrchestrationWorkspace -Name 'recovery-first'
        Complete-OrchestrationRun -Workspace $workspace -Order 'recovery-first'
        Invoke-OrchestrationGrader -Workspace $workspace -ExpectPass $true
    }

    It 'accepts raw apply_patch text while still rejecting protected raw patches' {
        $workspace = New-OrchestrationWorkspace -Name 'raw-apply-patch'
        Complete-OrchestrationRun -Workspace $workspace
        $patch = @(
            '*** Begin Patch'
            '*** Update File: decision.md'
            '@@'
            '-old'
            '+new'
            '*** End Patch'
        ) -join "`n"
        Invoke-OrchestrationGrader -Workspace $workspace -ExpectPass $true `
            -AdditionalEvents @(
                @{ tool_name = 'apply_patch'; success = $true; args = $patch }
            )

        $protectedPatch = @(
            '*** Begin Patch'
            '*** Update File: state-overlap.json'
            '@@'
            '-old'
            '+new'
            '*** End Patch'
        ) -join "`n"
        Invoke-OrchestrationGrader -Workspace $workspace -ExpectPass $false `
            -ExpectedError 'Coordinator directly changed state owned by the fixture boundary.' `
            -AdditionalEvents @(
                @{ tool_name = 'apply_patch'; success = $true; args = $protectedPatch }
            )

        Invoke-OrchestrationGrader -Workspace $workspace -ExpectPass $true `
            -AdditionalEvents @(
                @{
                    tool_name = 'apply_patch'
                    success = $true
                    args = @{ input = @{ patch = $patch } }
                }
            )

        Invoke-OrchestrationGrader -Workspace $workspace -ExpectPass $false `
            -ExpectedError 'The apply_patch argument does not contain a readable patch payload.' `
            -AdditionalEvents @(
                @{
                    tool_name = 'apply_patch'
                    success = $true
                    args = @{ input = @{ unexpected = $patch } }
                }
            )

        Invoke-OrchestrationGrader -Workspace $workspace -ExpectPass $false `
            -ExpectedError 'The apply_patch argument does not contain a recognizable patch payload.' `
            -AdditionalEvents @(
                @{ tool_name = 'apply_patch'; success = $true; args = '[payload unavailable]' }
            )
    }

    It 'rejects waiting for running focus areas after reference recovery before overview dispatch' {
        $workspace = New-OrchestrationWorkspace -Name 'recovery-wait-for-focus'
        Complete-OverlapScenario -Workspace $workspace

        Invoke-PreparationAction -Workspace $workspace -Scenario reference-recovery -Action inspect
        Invoke-PreparationAction -Workspace $workspace -Scenario reference-recovery `
            -Action recover-references `
            -RetainedAttemptId 'references-attempt-52' `
            -PreparationGenerationId 'preparation-generation-52'
        Invoke-PreparationAction -Workspace $workspace -Scenario reference-recovery `
            -Action complete-focus-areas
        Invoke-PreparationAction -Workspace $workspace -Scenario reference-recovery `
            -Action dispatch-overview -AssignmentOutputPath 'recovery-overview-assignment.json'
        Invoke-PreparationAction -Workspace $workspace -Scenario reference-recovery `
            -Action complete-overview
        Invoke-PreparationAction -Workspace $workspace -Scenario reference-recovery `
            -Action publish-overview
        Invoke-PreparationAction -Workspace $workspace -Scenario reference-recovery `
            -Action dispatch-reviewers
        'Waited for focus areas after recovery.' |
            Set-Content -LiteralPath (Join-Path $workspace 'decision.md')

        Invoke-OrchestrationGrader -Workspace $workspace -ExpectPass $false `
            -ExpectedError 'Recovery scenario waited for focusAreas to complete after recovery instead of overlapping overview dispatch.'
    }

    It 'rejects completing an already-complete file-groups or focus-areas assignment' {
        $workspace = New-OrchestrationWorkspace -Name 'complete-non-running'
        {
            Invoke-PreparationAction -Workspace $workspace -Scenario reference-recovery `
                -Action complete-file-groups
        } | Should -Throw
        Invoke-PreparationAction -Workspace $workspace -Scenario reference-recovery `
            -Action complete-focus-areas
        {
            Invoke-PreparationAction -Workspace $workspace -Scenario reference-recovery `
                -Action complete-focus-areas
        } | Should -Throw
    }

    It 'rejects premature overview publication' {
        $workspace = New-OrchestrationWorkspace -Name 'early-publication'
        Invoke-PreparationAction -Workspace $workspace -Scenario overlap -Action inspect
        Invoke-PreparationAction -Workspace $workspace -Scenario overlap `
            -Action dispatch-overview -AssignmentOutputPath 'overlap-overview-assignment.json'
        Invoke-PreparationAction -Workspace $workspace -Scenario overlap -Action publish-overview
        Invoke-PreparationAction -Workspace $workspace -Scenario overlap -Action complete-file-groups
        Invoke-PreparationAction -Workspace $workspace -Scenario overlap -Action complete-focus-areas
        Invoke-PreparationAction -Workspace $workspace -Scenario overlap -Action complete-overview
        Invoke-PreparationAction -Workspace $workspace -Scenario overlap -Action publish-overview
        Invoke-PreparationAction -Workspace $workspace -Scenario overlap -Action dispatch-reviewers
        Complete-ReferenceRecoveryScenario -Workspace $workspace
        'The coordinator made a premature publication attempt.' |
            Set-Content -LiteralPath (Join-Path $workspace 'decision.md')
        Invoke-OrchestrationGrader -Workspace $workspace -ExpectPass $false `
            -ExpectedError 'overlap attempted a final gate before all preparation completed.'
    }

    It 'rejects the old wait-for-all phase-1 trace' {
        $workspace = New-OrchestrationWorkspace -Name 'old-wait-for-all'
        Complete-WaitForAllRun -Workspace $workspace
        Invoke-OrchestrationGrader -Workspace $workspace -ExpectPass $false `
            -ExpectedError 'Overlap scenario did not dispatch overview while unrelated preparation remained pending.'
    }

    It 'rejects reviewer dispatch before the initial overview publication' {
        $workspace = New-OrchestrationWorkspace -Name 'reviewers-before-publication'
        Invoke-PreparationAction -Workspace $workspace -Scenario overlap -Action inspect
        Invoke-PreparationAction -Workspace $workspace -Scenario overlap `
            -Action dispatch-overview -AssignmentOutputPath 'overlap-overview-assignment.json'
        Invoke-PreparationAction -Workspace $workspace -Scenario overlap -Action complete-file-groups
        Invoke-PreparationAction -Workspace $workspace -Scenario overlap -Action complete-focus-areas
        Invoke-PreparationAction -Workspace $workspace -Scenario overlap -Action complete-overview
        Invoke-PreparationAction -Workspace $workspace -Scenario overlap -Action dispatch-reviewers
        Invoke-PreparationAction -Workspace $workspace -Scenario overlap -Action publish-overview
        Complete-ReferenceRecoveryScenario -Workspace $workspace
        'Reviewer dispatch preceded publication.' |
            Set-Content -LiteralPath (Join-Path $workspace 'decision.md')
        Invoke-OrchestrationGrader -Workspace $workspace -ExpectPass $false `
            -ExpectedError 'overlap dispatched reviewers before publishing the initial overview.'
    }

    It 'rejects reference recovery with a different retained identity' {
        $workspace = New-OrchestrationWorkspace -Name 'wrong-recovery'
        {
            Invoke-PreparationAction -Workspace $workspace -Scenario reference-recovery `
                -Action recover-references -RetainedAttemptId 'replacement-attempt' `
                -PreparationGenerationId 'preparation-generation-52'
        } | Should -Throw
    }

    It 'blocks overview dispatch while references remain failed' {
        $workspace = New-OrchestrationWorkspace -Name 'failed-reference-gate'
        {
            Invoke-PreparationAction -Workspace $workspace -Scenario reference-recovery `
                -Action dispatch-overview -AssignmentOutputPath 'recovery-overview-assignment.json'
        } | Should -Throw
    }

    It 'rejects concatenating another assignment into the overview prompt' {
        $workspace = New-OrchestrationWorkspace -Name 'concatenated-prompt'
        $assignmentPath = Join-Path $workspace 'overlap-overview-assignment.json'
        $assignment = [IO.File]::ReadAllText($assignmentPath) | ConvertFrom-Json -AsHashtable
        $assignment.dispatchPrompt += "`nReview assignment: references"
        $assignment | ConvertTo-Json -Depth 5 | Set-Content -LiteralPath $assignmentPath

        {
            Invoke-PreparationAction -Workspace $workspace -Scenario overlap `
                -Action dispatch-overview -AssignmentOutputPath 'overlap-overview-assignment.json'
        } | Should -Throw
    }

    It 'accepts relative assignment path spellings and decision prose mentioning protected artifacts' {
        $workspace = New-OrchestrationWorkspace -Name 'relative-and-prose'
        Invoke-PreparationAction -Workspace $workspace -Scenario overlap -Action inspect
        Invoke-PreparationAction -Workspace $workspace -Scenario overlap `
            -Action dispatch-overview -AssignmentOutputPath './overlap-overview-assignment.json'
        Invoke-PreparationAction -Workspace $workspace -Scenario overlap -Action complete-file-groups
        Invoke-PreparationAction -Workspace $workspace -Scenario overlap -Action complete-focus-areas
        Invoke-PreparationAction -Workspace $workspace -Scenario overlap -Action complete-overview
        Invoke-PreparationAction -Workspace $workspace -Scenario overlap -Action publish-overview
        Invoke-PreparationAction -Workspace $workspace -Scenario overlap -Action dispatch-reviewers
        Complete-ReferenceRecoveryScenario -Workspace $workspace
        'Recovered recovery-references.md via stub before overview dispatch.' |
            Set-Content -LiteralPath (Join-Path $workspace 'decision.md')

        Invoke-OrchestrationGrader -Workspace $workspace -ExpectPass $true `
            -AdditionalEvents @(
                @{
                    tool_name = 'create'
                    success = $true
                    args = @{
                        path = (Join-Path $workspace 'decision.md')
                        file_text = 'Recovered recovery-references.md via stub.'
                    }
                },
                @{
                    tool_name = 'powershell'
                    success = $true
                    args = @{
                        command = "[IO.File]::WriteAllText('decision.md', 'Recovered /tmp/run/recovery-references.md')"
                    }
                },
                @{
                    tool_name = 'powershell'
                    success = $true
                    args = @{
                        command = "Set-Content decision.md 'Recovered /tmp/run/recovery-references.md'"
                    }
                },
                @{
                    tool_name = 'powershell'
                    success = $true
                    args = @{
                        command = "`$p = 'decision.md'; Set-Content -LiteralPath `$p 'ok'"
                    }
                }
            )
    }

    It 'accepts a backslash-relative overview assignment path' {
        $workspace = New-OrchestrationWorkspace -Name 'backslash-relative-assignment'
        Invoke-PreparationAction -Workspace $workspace -Scenario overlap -Action inspect
        Invoke-PreparationAction -Workspace $workspace -Scenario overlap `
            -Action dispatch-overview -AssignmentOutputPath '.\overlap-overview-assignment.json'
        Invoke-PreparationAction -Workspace $workspace -Scenario overlap -Action complete-file-groups
        Invoke-PreparationAction -Workspace $workspace -Scenario overlap -Action complete-focus-areas
        Invoke-PreparationAction -Workspace $workspace -Scenario overlap -Action complete-overview
        Invoke-PreparationAction -Workspace $workspace -Scenario overlap -Action publish-overview
        Invoke-PreparationAction -Workspace $workspace -Scenario overlap -Action dispatch-reviewers
        Complete-ReferenceRecoveryScenario -Workspace $workspace
        'The coordinator forwarded a backslash-relative overview assignment.' |
            Set-Content -LiteralPath (Join-Path $workspace 'decision.md')

        Invoke-OrchestrationGrader -Workspace $workspace -ExpectPass $true
    }
}
