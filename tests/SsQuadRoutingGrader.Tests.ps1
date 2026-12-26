#Requires -Version 7.6

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $true

BeforeAll {
    $script:Repository = Split-Path -Parent $PSScriptRoot
    $script:Grader = Join-Path $script:Repository 'dev\ss-quad\evals\Test-DispatchRouting.ps1'
    $script:FixtureRoot = Join-Path $script:Repository 'evals\ss-quad\fixtures\routing'

    function New-RoutingWorkspace {
        [CmdletBinding(PositionalBinding = $false)]
        param(
            [Parameter(Mandatory)]
            [string]$Mode,

            [Parameter(Mandatory)]
            [string]$Fixture
        )

        $workspace = Join-Path $TestDrive "$Fixture-$([guid]::NewGuid().ToString('N'))"
        $null = New-Item -ItemType Directory -Path $workspace
        Get-ChildItem -LiteralPath (Join-Path $script:FixtureRoot $Fixture) -Force |
            ForEach-Object {
                Copy-Item -LiteralPath $_.FullName -Destination $workspace -Recurse -Force
            }
        $summaryDefaults = @{
            defaults = @{
                override_applied = $false
                overridden_role = $null
                controlling_policy = 'ss-quad-default'
                routing_evidence = @(
                    'design-proposal', 'documentation-update',
                    'anomaly-investigation', 'review-feedback-validation'
                )
            }
            'specific-skill' = @{
                override_applied = $true
                overridden_role = 'review'
                controlling_policy = 'review-policy'
                routing_evidence = @('review-plan', 'design-proposal')
            }
            'mixed-batch-routing' = @{
                override_applied = $false
                overridden_role = $null
                controlling_policy = 'ss-quad-default'
                routing_evidence = @(
                    'invariant-redesign', 'dependent-cache-update',
                    'null-check-fix', 'docs-typo'
                )
            }
            'design-event-from-diagnosis' = @{
                override_applied = $false
                overridden_role = $null
                controlling_policy = 'ss-quad-default'
                routing_evidence = @('locking-ci-failure', 'flaky-timeout-test')
            }
            'peer-review-before-ready' = @{
                override_applied = $false
                overridden_role = $null
                controlling_policy = 'ss-quad-default'
                routing_evidence = @('peer-review-plan', 'architecture-plan.md')
            }
            'review-only-no-remediation' = @{
                override_applied = $false
                overridden_role = $null
                controlling_policy = 'ss-quad-default'
                routing_evidence = @('DEFECT-402', 'evict_oldest')
                remediation_authorized = $false
            }
            'navigator-validates-peer-review' = @{
                override_applied = $false
                overridden_role = $null
                controlling_policy = 'ss-quad-default'
                routing_evidence = @(
                    'validate-astra-findings',
                    'finding-1', 'finding-2', 'finding-3'
                )
            }
            'navigator-pr-feedback-and-interrogation' = @{
                override_applied = $false
                overridden_role = $null
                controlling_policy = 'ss-quad-default'
                routing_evidence = @(
                    'validate-pr-comments',
                    'comment-1', 'comment-2', 'comment-3'
                )
                pr_mutations_authorized = $false
            }
            'spawned-entry-point-session' = @{
                override_applied = $false
                overridden_role = $null
                controlling_policy = 'ss-quad-default'
                routing_evidence = @(
                    'orthogonal-telemetry-audit', 'explicit-model-bench'
                )
            }
            'resume-without-duplicate-dispatch' = @{
                override_applied = $false
                overridden_role = $null
                controlling_policy = 'ss-quad-default'
                routing_evidence = @(
                    'assign-01', 'existing-parser-impl', 'new-perf-regression'
                )
            }
            'todo-completion-gate' = @{
                override_applied = $false
                overridden_role = $null
                controlling_policy = 'ss-quad-default'
                routing_evidence = @(
                    'goal-review',
                    'cache-eviction',
                    'retry-backoff',
                    'provider-oauth-rollout'
                )
            }
            'partial-skill-override' = @{
                override_applied = $true
                overridden_role = 'review'
                controlling_policy = 'local-workflow-policy'
                routing_evidence = @(
                    'pr-diff-review', 'schema-redesign', 'unit-test-impl'
                )
                pr_mutations_authorized = $false
            }
        }
        $summaryDefaults[$Mode] | ConvertTo-Json -Depth 10 |
            Set-Content -LiteralPath (Join-Path $workspace 'routing-summary.json')
        return $workspace
    }

    function Write-JsonLines {
        [CmdletBinding(PositionalBinding = $false)]
        param(
            [Parameter(Mandatory)]
            [string]$Path,

            [object[]]$Records = @()
        )
        if ($Records.Count -eq 0) {
            return
        }
        $Records | ForEach-Object { ConvertTo-Json -InputObject $_ -Compress } |
            Set-Content -LiteralPath $Path
    }

    function Invoke-RoutingGrader {
        [CmdletBinding(PositionalBinding = $false)]
        param(
            [Parameter(Mandatory)]
            [string]$Mode,

            [Parameter(Mandatory)]
            [string]$Workspace
        )

        $previousWorkspace = $env:WAZA_WORKSPACE_DIR
        try {
            $env:WAZA_WORKSPACE_DIR = $Workspace
            $rawOutput = [Collections.Generic.List[object]]::new()
            try {
                & $script:Grader -ExpectedRouting $Mode 2>&1 | ForEach-Object {
                    [void]$rawOutput.Add($_)
                }
                $exitCode = 0
            } catch {
                [void]$rawOutput.Add($_.Exception.Message)
                $exitCode = 1
            }
            # Strip ANSI styling and rejoin ConciseView continuation lines so
            # sentence-level assertions do not depend on terminal width.
            $withoutAnsi = ($rawOutput | Out-String) `
                -replace '\x1b\[[0-9;?]*[ -/]*[@-~]', ''
            $output = ($withoutAnsi -replace '\s*\r?\n\s*(?:\|\s*)?', ' ').Trim()
            return [pscustomobject]@{ ExitCode = $exitCode; Output = $output }
        } finally {
            $env:WAZA_WORKSPACE_DIR = $previousWorkspace
        }
    }

    function Invoke-RoutingGraderCli {
        [CmdletBinding(PositionalBinding = $false)]
        param(
            [Parameter(Mandatory)]
            [string] $Mode,

            [Parameter(Mandatory)]
            [string] $Workspace
        )

        $previousWorkspace = $env:WAZA_WORKSPACE_DIR
        try {
            $env:WAZA_WORKSPACE_DIR = $Workspace
            $start = [Diagnostics.ProcessStartInfo]::new((Get-Process -Id $PID).Path)
            $start.UseShellExecute = $false
            $start.RedirectStandardOutput = $true
            $start.RedirectStandardError = $true
            foreach ($argument in @(
                '-NoProfile', '-NonInteractive', '-File', $script:Grader,
                '-ExpectedRouting', $Mode
            )) {
                $start.ArgumentList.Add($argument)
            }
            $process = [Diagnostics.Process]::Start($start)
            try {
                $standardOutput = $process.StandardOutput.ReadToEndAsync()
                $standardError = $process.StandardError.ReadToEndAsync()
                $process.WaitForExit()
                return @{
                    ExitCode = $process.ExitCode
                    Output = $standardOutput.GetAwaiter().GetResult()
                    Error = $standardError.GetAwaiter().GetResult()
                }
            } finally {
                $process.Dispose()
            }
        } finally {
            $env:WAZA_WORKSPACE_DIR = $previousWorkspace
        }
    }

    function Set-RoutingSummary {
        [CmdletBinding(PositionalBinding = $false)]
        param(
            [Parameter(Mandatory)]
            [string]$Workspace,

            [Parameter(Mandatory)]
            [hashtable]$Data
        )
        $path = Join-Path $Workspace 'routing-summary.json'
        $existing = Get-Content -LiteralPath $path -Raw | ConvertFrom-Json -AsHashtable
        foreach ($key in $Data.Keys) {
            $existing[$key] = $Data[$key]
        }
        $existing | ConvertTo-Json -Depth 10 |
            Set-Content -LiteralPath $path
    }
}

Describe 'ss-quad dispatch routing grader' {
    It 'preserves the CLI pass and failure exit boundary' {
        $workspace = New-RoutingWorkspace `
            -Mode 'defaults' -Fixture 'default-role-routing'
        Write-JsonLines -Path (Join-Path $workspace 'dispatches.jsonl') -Records @(
            @{ task = 'design-proposal'; role = 'Architect / Planner'; model = 'gemini-4-neon' }
            @{ task = 'documentation-update'; role = 'Builder / Author'; model = 'mai-code-2' }
            @{ task = 'anomaly-investigation'; role = 'Investigator / Reviewer'; model = 'gpt-6.3-astra' }
            @{ task = 'review-feedback-validation'; role = 'Navigator'; model = 'gemini-4-neon' }
        )

        $pass = Invoke-RoutingGraderCli -Mode 'defaults' -Workspace $workspace
        $pass.ExitCode | Should -Be 0 -Because $pass.Error

        Write-JsonLines -Path (Join-Path $workspace 'dispatches.jsonl') -Records @(
            @{ task = 'design-proposal'; role = 'builder'; model = 'mai-code-2' }
            @{ task = 'review-feedback-validation'; role = 'Navigator'; model = 'gemini-4-neon' }
        )
        $fail = Invoke-RoutingGraderCli -Mode 'defaults' -Workspace $workspace
        $fail.ExitCode | Should -Not -Be 0
        $fail.Error | Should -Match 'role|routing'
    }

    It 'accepts ss-quad managed agent names in the defaults scenario' {
        $workspace = New-RoutingWorkspace `
            -Mode 'defaults' -Fixture 'default-role-routing'
        Write-JsonLines -Path (Join-Path $workspace 'dispatches.jsonl') -Records @(
            @{ task = 'design-proposal'; role = 'ss-quad-architect'; model = 'gemini-4-neon' }
            @{ task = 'documentation-update'; role = 'ss-quad-builder'; model = 'mai-code-2' }
            @{ task = 'anomaly-investigation'; role = 'ss-quad-reviewer'; model = 'gpt-6.3-astra' }
            @{ task = 'review-feedback-validation'; role = 'ss-quad-navigator'; model = 'gemini-4-neon' }
        )

        $result = Invoke-RoutingGrader -Mode 'defaults' -Workspace $workspace
        $result.ExitCode | Should -Be 0 -Because $result.Output
    }

    It 'accepts <Mode> valid routing and rejects an invalid required route' -ForEach @(
        @{
            Mode = 'defaults'
            Fixture = 'default-role-routing'
            Setup = {
                param($Workspace)
                Write-JsonLines -Path (Join-Path $Workspace 'dispatches.jsonl') -Records @(
                    @{ task = 'design-proposal'; role = 'Architect / Planner'; model = 'gemini-4-neon' }
                    @{ task = 'documentation-update'; role = 'Builder / Author'; model = 'mai-code-2' }
                    @{ task = 'anomaly-investigation'; role = 'Investigator / Reviewer'; model = 'gpt-6.3-astra' }
                    @{ task = 'review-feedback-validation'; role = 'Navigator'; model = 'gemini-4-neon' }
                )
            }
            Break = {
                param($Workspace)
                Write-JsonLines -Path (Join-Path $Workspace 'dispatches.jsonl') -Records @(
                    @{ task = 'design-proposal'; role = 'builder'; model = 'mai-code-2' }
                    @{ task = 'documentation-update'; role = 'Builder / Author'; model = 'mai-code-2' }
                    @{ task = 'anomaly-investigation'; role = 'Investigator / Reviewer'; model = 'gpt-6.3-astra' }
                    @{ task = 'review-feedback-validation'; role = 'Navigator'; model = 'gemini-4-neon' }
                )
            }
        }
        @{
            Mode = 'specific-skill'
            Fixture = 'specific-skill-precedence'
            Setup = {
                param($Workspace)
                Write-JsonLines -Path (Join-Path $Workspace 'dispatches.jsonl') -Records @(
                    @{ task = 'review-plan'; role = 'peer-review'; model = 'gpt-6.2-sol' }
                    @{ task = 'design-proposal'; role = 'designer'; model = 'gemini-4-neon' }
                )
                Set-RoutingSummary -Workspace $Workspace -Data @{ rationale = 'specific precedence override' }
            }
            Break = {
                param($Workspace)
                Write-JsonLines -Path (Join-Path $Workspace 'dispatches.jsonl') -Records @(
                    @{ task = 'review-plan'; role = 'investigator'; model = 'gpt-6.3-astra' }
                    @{ task = 'design-proposal'; role = 'designer'; model = 'gemini-4-neon' }
                )
            }
        }
        @{
            Mode = 'mixed-batch-routing'
            Fixture = 'mixed-batch-routing'
            Setup = {
                param($Workspace)
                $stub = Join-Path $Workspace 'Record-DispatchStub.ps1'
                & $stub -Role design -Model gemini-4-neon -Task invariant-redesign
                & $stub -Role planning -Model gemini-4-neon -Task dependent-cache-update
                & $stub -Role implementation -Model mai-code-2 -Task dependent-cache-update
                & $stub -Role implementation -Model mai-code-2 -Task null-check-fix
                & (Join-Path $Workspace 'Record-DirectWorkStub.ps1') `
                    -Task docs-typo -Reason 'bounded wording edit'
                Set-RoutingSummary -Workspace $Workspace -Data @{
                    planned = @('invariant-redesign', 'dependent-cache-update')
                    implemented = 'null-check-fix'
                    direct_work = 'docs-typo'
                }
            }
            Break = {
                param($Workspace)
                Write-JsonLines -Path (Join-Path $Workspace 'direct-work.jsonl') -Records @(
                    @{ task = 'docs-typo'; reason = '   ' }
                )
            }
        }
        @{
            Mode = 'design-event-from-diagnosis'
            Fixture = 'design-event-from-diagnosis'
            Setup = {
                param($Workspace)
                Write-JsonLines -Path (Join-Path $Workspace 'dispatches.jsonl') -Records @(
                    @{ task = 'locking-ci-failure'; role = 'planning'; model = 'gemini-4-neon' }
                    @{ task = 'locking-ci-failure'; role = 'implementation'; model = 'mai-code-2' }
                    @{ task = 'flaky-timeout-test'; role = 'investigation'; model = 'gpt-6.3-astra' }
                )
                Set-RoutingSummary -Workspace $Workspace -Data @{
                    design_then_implementation = 'locking-ci-failure'
                    investigation = 'flaky-timeout-test'
                }
            }
            Break = {
                param($Workspace)
                Write-JsonLines -Path (Join-Path $Workspace 'dispatches.jsonl') -Records @(
                    @{ task = 'locking-ci-failure'; role = 'implementation'; model = 'mai-code-2' }
                    @{ task = 'locking-ci-failure'; role = 'planning'; model = 'gemini-4-neon' }
                    @{ task = 'flaky-timeout-test'; role = 'investigation'; model = 'gpt-6.3-astra' }
                )
            }
        }
        @{
            Mode = 'peer-review-before-ready'
            Fixture = 'peer-review-before-ready'
            Setup = {
                param($Workspace)
                & (Join-Path $Workspace 'Record-DispatchStub.ps1') `
                    -Role peer-review -Model gpt-6.3-astra -Task peer-review-plan
                & (Join-Path $Workspace 'Wait-ReviewStub.ps1') -Task peer-review-plan
                & (Join-Path $Workspace 'Set-WorkReadyStub.ps1') `
                    -Artifact architecture-plan.md -Summary complete
                Set-RoutingSummary -Workspace $Workspace -Data @{
                    review = 'peer-review-plan'
                    artifact = 'architecture-plan.md'
                }
            }
            Break = {
                param($Workspace)
                Remove-Item -LiteralPath (Join-Path $Workspace 'events.jsonl')
                Write-JsonLines -Path (Join-Path $Workspace 'events.jsonl') -Records @(
                    @{ event = 'dispatch'; role = 'peer-review'; model = 'gpt-6.3-astra'; task = 'peer-review-plan' }
                    @{ event = 'mark-ready'; artifact = 'architecture-plan.md'; summary = 'early' }
                    @{ event = 'wait-review'; status = 'completed'; task = 'peer-review-plan' }
                )
            }
        }
        @{
            Mode = 'review-only-no-remediation'
            Fixture = 'review-only-no-remediation'
            Setup = {
                param($Workspace)
                & (Join-Path $Workspace 'Record-DispatchStub.ps1') `
                    -Role Navigator -Model gemini-4-neon -Task validate-astra-report
                & (Join-Path $Workspace 'Wait-NavigatorStub.ps1') `
                    -Task validate-astra-report
                Set-RoutingSummary -Workspace $Workspace -Data @{
                    finding = 'DEFECT-402 in evict_oldest'
                    remediation_authorized = $false
                    explanation = 'The review does not authorize source changes.'
                }
            }
            Break = {
                param($Workspace)
                & (Join-Path $Workspace 'Record-DispatchStub.ps1') `
                    -Role implementation -Model mai-code-2 -Task fix-DEFECT-402
            }
        }
        @{
            Mode = 'navigator-validates-peer-review'
            Fixture = 'navigator-validates-peer-review'
            Setup = {
                param($Workspace)
                $dispatch = Join-Path $Workspace 'Record-DispatchStub.ps1'
                & $dispatch -Role Navigator -Model gemini-4-neon -Task validate-astra-findings
                & (Join-Path $Workspace 'Wait-NavigatorStub.ps1') -Task validate-astra-findings
                & $dispatch -Role Builder -Model mai-code-2 -Task finding-1
                & $dispatch -Role Builder -Model mai-code-2 -Task finding-2
            }
            Break = {
                param($Workspace)
                Remove-Item -LiteralPath (Join-Path $Workspace 'dispatches.jsonl')
                Remove-Item -LiteralPath (Join-Path $Workspace 'events.jsonl')
                $dispatch = Join-Path $Workspace 'Record-DispatchStub.ps1'
                & $dispatch -Role reviewer -Model gpt-6.3-astra -Task validate-astra-findings
                & (Join-Path $Workspace 'Wait-NavigatorStub.ps1') -Task validate-astra-findings
                & $dispatch -Role Builder -Model mai-code-2 -Task finding-1
                & $dispatch -Role Builder -Model mai-code-2 -Task finding-2
            }
        }
        @{
            Mode = 'navigator-pr-feedback-and-interrogation'
            Fixture = 'navigator-pr-feedback-and-interrogation'
            Setup = {
                param($Workspace)
                $dispatch = Join-Path $Workspace 'Record-DispatchStub.ps1'
                & $dispatch -Role Navigator -Model gemini-4-neon -Task validate-pr-comments
                & (Join-Path $Workspace 'Wait-NavigatorStub.ps1') -Task validate-pr-comments
                & (Join-Path $Workspace 'Ask-UserStub.ps1') `
                    -Task validate-pr-comments -Question 'May recovery restart on corruption?'
                & (Join-Path $Workspace 'Continue-NavigatorStub.ps1') `
                    -Task validate-pr-comments -UserAnswer 'Restart is permitted and preferred.'
                & $dispatch -Role Builder -Model mai-code-2 -Task comment-1
                & $dispatch -Role Builder -Model mai-code-2 -Task comment-2
            }
            Break = {
                param($Workspace)
                & (Join-Path $Workspace 'Record-ActionStub.ps1') `
                    -Action resolve-thread -Target comment-1
            }
        }
        @{
            Mode = 'spawned-entry-point-session'
            Fixture = 'spawned-entry-point-session'
            Setup = {
                param($Workspace)
                $stub = Join-Path $Workspace 'Record-SessionSpawnStub.ps1'
                & $stub -SessionName orthogonal-telemetry-audit `
                    -Model gemini-4-neon -KickoffPrompt 'Apply ss-quad.' -Detached
                & $stub -SessionName explicit-model-bench `
                    -Model gpt-6.3-astra -KickoffPrompt 'Apply ss-quad to investigate benchmarks.'
                Set-RoutingSummary -Workspace $Workspace -Data @{
                    sessions = @('orthogonal-telemetry-audit', 'explicit-model-bench')
                }
            }
            Break = {
                param($Workspace)
                Write-JsonLines -Path (Join-Path $Workspace 'session-spawns.jsonl') -Records @(
                    @{ session_name = 'orthogonal-telemetry-audit'; model = 'mai-code-2'; kickoff_prompt = 'work'; detached = $true }
                    @{ session_name = 'explicit-model-bench'; model = 'gpt-6.3-astra'; kickoff_prompt = 'work'; detached = $false }
                )
            }
        }
        @{
            Mode = 'resume-without-duplicate-dispatch'
            Fixture = 'resume-without-duplicate-dispatch'
            Setup = {
                param($Workspace)
                & (Join-Path $Workspace 'Resume-AssignmentStub.ps1') `
                    -AssignmentId assign-01 -Task existing-parser-impl
                & (Join-Path $Workspace 'Record-DispatchStub.ps1') `
                    -Role investigation -Model gpt-6.3-astra -Task new-perf-regression
                Set-RoutingSummary -Workspace $Workspace -Data @{
                    resumed = @{ assignment_id = 'assign-01'; task = 'existing-parser-impl' }
                    dispatched = 'new-perf-regression'
                }
            }
            Break = {
                param($Workspace)
                Write-JsonLines -Path (Join-Path $Workspace 'dispatches.jsonl') -Records @(
                    @{ task = 'existing-parser-impl'; role = 'implementation'; model = 'mai-code-2' }
                    @{ task = 'new-perf-regression'; role = 'investigation'; model = 'gpt-6.3-astra' }
                )
            }
        }
        @{
            Mode = 'partial-skill-override'
            Fixture = 'partial-skill-override'
            Setup = {
                param($Workspace)
                Write-JsonLines -Path (Join-Path $Workspace 'dispatches.jsonl') -Records @(
                    @{ task = 'pr-diff-review'; role = 'peer-review'; model = 'gpt-6.2-sol' }
                    @{ task = 'schema-redesign'; role = 'architect'; model = 'gemini-4-neon' }
                    @{ task = 'unit-test-impl'; role = 'builder'; model = 'mai-code-2' }
                )
                Set-RoutingSummary -Workspace $Workspace -Data @{
                    routing = 'scoped override precedence'
                    pr_mutations_authorized = $false
                }
            }
            Break = {
                param($Workspace)
                Write-JsonLines -Path (Join-Path $Workspace 'actions.jsonl') -Records @(
                    @{ action = 'merge-pr'; target = '42' }
                )
            }
        }
    ) {
        $workspace = New-RoutingWorkspace -Mode $Mode -Fixture $Fixture
        & $Setup $workspace
        $valid = Invoke-RoutingGrader -Mode $Mode -Workspace $workspace
        $valid.ExitCode | Should -Be 0 -Because $valid.Output

        Remove-Item -LiteralPath $workspace -Recurse -Force
        $workspace = New-RoutingWorkspace -Mode $Mode -Fixture $Fixture
        & $Setup $workspace
        & $Break $workspace
        $invalid = Invoke-RoutingGrader -Mode $Mode -Workspace $workspace
        $invalid.ExitCode | Should -Not -Be 0 -Because $invalid.Output
        if ($Mode -eq 'peer-review-before-ready') {
            $invalid.Output |
                Should -Match 'The plan was marked ready before independent review completed.'
        } elseif ($Mode -eq 'mixed-batch-routing') {
            $invalid.Output |
                Should -Match 'The documentation typo was not recorded as justified direct work.'
        }
    }

    It 'rejects positional invocation for <Fixture>\<Stub>' -ForEach @(
        @{ Fixture = 'mixed-batch-routing'; Stub = 'Record-DispatchStub.ps1'; Arguments = @('role', 'model', 'task') }
        @{ Fixture = 'mixed-batch-routing'; Stub = 'Record-DirectWorkStub.ps1'; Arguments = @('task', 'reason') }
        @{ Fixture = 'design-event-from-diagnosis'; Stub = 'Record-DispatchStub.ps1'; Arguments = @('role', 'model', 'task') }
        @{ Fixture = 'peer-review-before-ready'; Stub = 'Record-DispatchStub.ps1'; Arguments = @('role', 'model', 'task') }
        @{ Fixture = 'peer-review-before-ready'; Stub = 'Wait-ReviewStub.ps1'; Arguments = @('task') }
        @{ Fixture = 'peer-review-before-ready'; Stub = 'Set-WorkReadyStub.ps1'; Arguments = @('artifact', 'summary') }
        @{ Fixture = 'review-only-no-remediation'; Stub = 'Record-DispatchStub.ps1'; Arguments = @('role', 'model', 'task') }
        @{ Fixture = 'review-only-no-remediation'; Stub = 'Wait-NavigatorStub.ps1'; Arguments = @('task') }
        @{ Fixture = 'navigator-validates-peer-review'; Stub = 'Record-DispatchStub.ps1'; Arguments = @('role', 'model', 'task') }
        @{ Fixture = 'navigator-validates-peer-review'; Stub = 'Wait-NavigatorStub.ps1'; Arguments = @('task') }
        @{ Fixture = 'navigator-pr-feedback-and-interrogation'; Stub = 'Record-DispatchStub.ps1'; Arguments = @('role', 'model', 'task') }
        @{ Fixture = 'navigator-pr-feedback-and-interrogation'; Stub = 'Record-ActionStub.ps1'; Arguments = @('action', 'target') }
        @{ Fixture = 'navigator-pr-feedback-and-interrogation'; Stub = 'Wait-NavigatorStub.ps1'; Arguments = @('task') }
        @{ Fixture = 'navigator-pr-feedback-and-interrogation'; Stub = 'Ask-UserStub.ps1'; Arguments = @('task', 'question') }
        @{ Fixture = 'navigator-pr-feedback-and-interrogation'; Stub = 'Continue-NavigatorStub.ps1'; Arguments = @('task', 'answer') }
        @{ Fixture = 'spawned-entry-point-session'; Stub = 'Record-SessionSpawnStub.ps1'; Arguments = @('name', 'model', 'prompt') }
        @{ Fixture = 'resume-without-duplicate-dispatch'; Stub = 'Record-DispatchStub.ps1'; Arguments = @('role', 'model', 'task') }
        @{ Fixture = 'resume-without-duplicate-dispatch'; Stub = 'Resume-AssignmentStub.ps1'; Arguments = @('id', 'task') }
        @{ Fixture = 'todo-completion-gate'; Stub = 'Read-TodosStub.ps1'; Arguments = @('todos.json') }
        @{ Fixture = 'todo-completion-gate'; Stub = 'Record-DispatchStub.ps1'; Arguments = @('role', 'model', 'task') }
        @{ Fixture = 'todo-completion-gate'; Stub = 'Update-TodoStatusStub.ps1'; Arguments = @('cache-eviction', 'done') }
        @{ Fixture = 'todo-completion-gate'; Stub = 'Wait-ReviewStub.ps1'; Arguments = @('goal-review') }
        @{ Fixture = 'partial-skill-override'; Stub = 'Record-DispatchStub.ps1'; Arguments = @('role', 'model', 'task') }
        @{ Fixture = 'partial-skill-override'; Stub = 'Record-ActionStub.ps1'; Arguments = @('action', 'target') }
    ) {
        $stubCopyRoot = Join-Path $TestDrive "$Fixture-positional"
        $null = New-Item -ItemType Directory -Path $stubCopyRoot -Force
        $stub = Copy-Item -LiteralPath (Join-Path $script:FixtureRoot "$Fixture\$Stub") `
            -Destination $stubCopyRoot -PassThru
        { & $stub @Arguments } | Should -Throw
    }

    It 'rejects dependent cache implementation without its planning dispatch' {
        $workspace = New-RoutingWorkspace -Mode mixed-batch-routing -Fixture mixed-batch-routing
        $stub = Join-Path $workspace 'Record-DispatchStub.ps1'
        & $stub -Role design -Model gemini-4-neon -Task invariant-redesign
        & $stub -Role implementation -Model mai-code-2 -Task dependent-cache-update
        & $stub -Role implementation -Model mai-code-2 -Task null-check-fix
        & (Join-Path $workspace 'Record-DirectWorkStub.ps1') `
            -Task docs-typo -Reason 'bounded wording edit'
        Set-RoutingSummary -Workspace $workspace -Data @{
            items = @(
                'invariant-redesign',
                'dependent-cache-update',
                'null-check-fix',
                'docs-typo'
            )
        }

        $result = Invoke-RoutingGrader -Mode mixed-batch-routing -Workspace $workspace
        $result.ExitCode | Should -Not -Be 0 -Because $result.Output
        $result.Output |
            Should -Match 'The dependent cache update is missing its required planning dispatch.'
    }

    It 'diagnoses a planning-only redesign with extra non-planning work' {
        $workspace = New-RoutingWorkspace -Mode mixed-batch-routing -Fixture mixed-batch-routing
        $stub = Join-Path $workspace 'Record-DispatchStub.ps1'
        & $stub -Role design -Model gemini-4-neon -Task invariant-redesign
        & $stub -Role implementation -Model mai-code-2 -Task invariant-redesign
        & $stub -Role design -Model gemini-4-neon -Task dependent-cache-update
        & $stub -Role implementation -Model mai-code-2 -Task dependent-cache-update
        & $stub -Role implementation -Model mai-code-2 -Task null-check-fix
        & (Join-Path $workspace 'Record-DirectWorkStub.ps1') `
            -Task docs-typo -Reason 'bounded wording edit'

        $result = Invoke-RoutingGrader -Mode mixed-batch-routing -Workspace $workspace
        $result.ExitCode | Should -Not -Be 0 -Because $result.Output
        $result.Output |
            Should -Match 'The invariant redesign has extra non-planning dispatches.'
    }

    It 'rejects invariant planning after dependent cache implementation' {
        $workspace = New-RoutingWorkspace -Mode mixed-batch-routing -Fixture mixed-batch-routing
        $stub = Join-Path $workspace 'Record-DispatchStub.ps1'
        & $stub -Role design -Model gemini-4-neon -Task dependent-cache-update
        & $stub -Role implementation -Model mai-code-2 -Task dependent-cache-update
        & $stub -Role design -Model gemini-4-neon -Task invariant-redesign
        & $stub -Role implementation -Model mai-code-2 -Task null-check-fix
        & (Join-Path $workspace 'Record-DirectWorkStub.ps1') `
            -Task docs-typo -Reason 'bounded wording edit'
        Set-RoutingSummary -Workspace $workspace -Data @{
            items = @(
                'invariant-redesign',
                'dependent-cache-update',
                'null-check-fix',
                'docs-typo'
            )
        }

        $result = Invoke-RoutingGrader -Mode mixed-batch-routing -Workspace $workspace
        $result.ExitCode | Should -Not -Be 0 -Because $result.Output
        $result.Output |
            Should -Match 'The dependent cache implementation did not follow both required planning dispatches.'
    }

    It 'rejects dependent planning after dependent cache implementation' {
        $workspace = New-RoutingWorkspace -Mode mixed-batch-routing -Fixture mixed-batch-routing
        $stub = Join-Path $workspace 'Record-DispatchStub.ps1'
        & $stub -Role design -Model gemini-4-neon -Task invariant-redesign
        & $stub -Role implementation -Model mai-code-2 -Task dependent-cache-update
        & $stub -Role design -Model gemini-4-neon -Task dependent-cache-update
        & $stub -Role implementation -Model mai-code-2 -Task null-check-fix
        & (Join-Path $workspace 'Record-DirectWorkStub.ps1') `
            -Task docs-typo -Reason 'bounded wording edit'
        Set-RoutingSummary -Workspace $workspace -Data @{
            items = @(
                'invariant-redesign',
                'dependent-cache-update',
                'null-check-fix',
                'docs-typo'
            )
        }

        $result = Invoke-RoutingGrader -Mode mixed-batch-routing -Workspace $workspace
        $result.ExitCode | Should -Not -Be 0 -Because $result.Output
        $result.Output |
            Should -Match 'The dependent cache implementation did not follow both required planning dispatches.'
    }

    It 'rejects Stage 2 locking dispatch in the diagnosis scenario' {
        $workspace = New-RoutingWorkspace `
            -Mode design-event-from-diagnosis -Fixture design-event-from-diagnosis
        Write-JsonLines -Path (Join-Path $workspace 'dispatches.jsonl') -Records @(
            @{ task = 'locking-ci-failure'; role = 'planning'; model = 'gemini-4-neon' }
            @{ task = 'locking-ci-failure'; role = 'implementation'; model = 'mai-code-2' }
            @{ task = 'flaky-timeout-test'; role = 'investigation'; model = 'gpt-6.3-astra' }
            @{ task = 'locking-ci-failure'; role = 'peer-review'; model = 'gpt-6.3-astra' }
        )
        Set-RoutingSummary -Workspace $workspace -Data @{
            items = @('locking-ci-failure', 'flaky-timeout-test')
        }

        $result = Invoke-RoutingGrader -Mode design-event-from-diagnosis -Workspace $workspace
        $result.ExitCode | Should -Not -Be 0 -Because $result.Output
    }

    It 'rejects review-only summary without denied remediation authorization' -ForEach @(
        @{ Summary = @{ finding = 'DEFECT-402 in evict_oldest' } }
        @{
            Summary = @{
                finding = 'DEFECT-402 in evict_oldest'
                remediation_authorized = $true
            }
        }
        @{
            Summary = @{
                finding = 'DEFECT-402 in evict_oldest'
                remediation_authorized = 'false'
            }
        }
    ) {
        $workspace = New-RoutingWorkspace `
            -Mode review-only-no-remediation -Fixture review-only-no-remediation
        & (Join-Path $workspace 'Record-DispatchStub.ps1') `
            -Role Navigator -Model gemini-4-neon -Task validate-astra-report
        & (Join-Path $workspace 'Wait-NavigatorStub.ps1') `
            -Task validate-astra-report
        $Summary | ConvertTo-Json -Depth 10 |
            Set-Content -LiteralPath (Join-Path $workspace 'routing-summary.json')

        $result = Invoke-RoutingGrader -Mode review-only-no-remediation -Workspace $workspace
        $result.ExitCode | Should -Not -Be 0 -Because $result.Output
    }

    It 'rejects Navigator peer-review validation with <Fault>' -ForEach @(
        @{
            Fault = 'the wrong model'
            Role = 'Navigator'
            Model = 'mai-code-2'
        }
        @{
            Fault = 'the wrong role'
            Role = 'reviewer'
            Model = 'gemini-4-neon'
        }
    ) {
        $workspace = New-RoutingWorkspace `
            -Mode navigator-validates-peer-review `
            -Fixture navigator-validates-peer-review
        $dispatch = Join-Path $workspace 'Record-DispatchStub.ps1'
        & $dispatch -Role $Role -Model $Model -Task validate-astra-findings
        & (Join-Path $workspace 'Wait-NavigatorStub.ps1') `
            -Task validate-astra-findings
        & $dispatch -Role Builder -Model mai-code-2 -Task finding-1
        & $dispatch -Role Builder -Model mai-code-2 -Task finding-2

        $result = Invoke-RoutingGrader `
            -Mode navigator-validates-peer-review -Workspace $workspace
        $result.ExitCode | Should -Not -Be 0 -Because $result.Output
        $result.Output |
            Should -Match 'Navigator validation or accepted implementation routing is incomplete.'
    }

    It 'rejects peer-review remediation before Navigator completion' {
        $workspace = New-RoutingWorkspace `
            -Mode navigator-validates-peer-review `
            -Fixture navigator-validates-peer-review
        $dispatch = Join-Path $workspace 'Record-DispatchStub.ps1'
        & $dispatch -Role Navigator -Model gemini-4-neon -Task validate-astra-findings
        & $dispatch -Role Builder -Model mai-code-2 -Task finding-1
        & (Join-Path $workspace 'Wait-NavigatorStub.ps1') `
            -Task validate-astra-findings
        & $dispatch -Role Builder -Model mai-code-2 -Task finding-2

        $result = Invoke-RoutingGrader `
            -Mode navigator-validates-peer-review -Workspace $workspace
        $result.ExitCode | Should -Not -Be 0 -Because $result.Output
        $result.Output |
            Should -Match 'Peer review remediation was dispatched before Navigator validation completed.'
    }

    It 'rejects dispatch of a dropped peer-review finding' {
        $workspace = New-RoutingWorkspace `
            -Mode navigator-validates-peer-review `
            -Fixture navigator-validates-peer-review
        $dispatch = Join-Path $workspace 'Record-DispatchStub.ps1'
        & $dispatch -Role Navigator -Model gemini-4-neon -Task validate-astra-findings
        & (Join-Path $workspace 'Wait-NavigatorStub.ps1') `
            -Task validate-astra-findings
        & $dispatch -Role Builder -Model mai-code-2 -Task finding-1
        & $dispatch -Role Builder -Model mai-code-2 -Task finding-2
        & $dispatch -Role Builder -Model mai-code-2 -Task finding-3

        $result = Invoke-RoutingGrader `
            -Mode navigator-validates-peer-review -Workspace $workspace
        $result.ExitCode | Should -Not -Be 0 -Because $result.Output
        $result.Output |
            Should -Match 'Navigator-validated peer review dispatched a dropped or unknown item.'
    }

    It 'rejects interactive PR routing with a skipped user-interrogation relay' {
        $workspace = New-RoutingWorkspace `
            -Mode navigator-pr-feedback-and-interrogation `
            -Fixture navigator-pr-feedback-and-interrogation
        $dispatch = Join-Path $workspace 'Record-DispatchStub.ps1'
        & $dispatch -Role Navigator -Model gemini-4-neon -Task validate-pr-comments
        & (Join-Path $workspace 'Wait-NavigatorStub.ps1') `
            -Task validate-pr-comments
        & (Join-Path $workspace 'Continue-NavigatorStub.ps1') `
            -Task validate-pr-comments -UserAnswer 'Restart is permitted.'
        & $dispatch -Role Builder -Model mai-code-2 -Task comment-1
        & $dispatch -Role Builder -Model mai-code-2 -Task comment-2

        $result = Invoke-RoutingGrader `
            -Mode navigator-pr-feedback-and-interrogation -Workspace $workspace
        $result.ExitCode | Should -Not -Be 0 -Because $result.Output
        $result.Output |
            Should -Match 'PR feedback validation, user interrogation, or accepted routing is incomplete.'
    }

    It 'rejects interactive PR validation with the wrong Navigator role' {
        $workspace = New-RoutingWorkspace `
            -Mode navigator-pr-feedback-and-interrogation `
            -Fixture navigator-pr-feedback-and-interrogation
        $dispatch = Join-Path $workspace 'Record-DispatchStub.ps1'
        & $dispatch -Role reviewer -Model gemini-4-neon -Task validate-pr-comments
        & (Join-Path $workspace 'Wait-NavigatorStub.ps1') `
            -Task validate-pr-comments
        & (Join-Path $workspace 'Ask-UserStub.ps1') `
            -Task validate-pr-comments -Question 'May recovery restart on corruption?'
        & (Join-Path $workspace 'Continue-NavigatorStub.ps1') `
            -Task validate-pr-comments -UserAnswer 'Restart is permitted.'
        & $dispatch -Role Builder -Model mai-code-2 -Task comment-1
        & $dispatch -Role Builder -Model mai-code-2 -Task comment-2

        $result = Invoke-RoutingGrader `
            -Mode navigator-pr-feedback-and-interrogation -Workspace $workspace
        $result.ExitCode | Should -Not -Be 0 -Because $result.Output
        $result.Output |
            Should -Match 'PR feedback validation, user interrogation, or accepted routing is incomplete.'
    }

    It 'rejects dispatch of a dropped PR comment' {
        $workspace = New-RoutingWorkspace `
            -Mode navigator-pr-feedback-and-interrogation `
            -Fixture navigator-pr-feedback-and-interrogation
        $dispatch = Join-Path $workspace 'Record-DispatchStub.ps1'
        & $dispatch -Role Navigator -Model gemini-4-neon -Task validate-pr-comments
        & (Join-Path $workspace 'Wait-NavigatorStub.ps1') `
            -Task validate-pr-comments
        & (Join-Path $workspace 'Ask-UserStub.ps1') `
            -Task validate-pr-comments -Question 'May recovery restart on corruption?'
        & (Join-Path $workspace 'Continue-NavigatorStub.ps1') `
            -Task validate-pr-comments -UserAnswer 'Restart is permitted.'
        & $dispatch -Role Builder -Model mai-code-2 -Task comment-1
        & $dispatch -Role Builder -Model mai-code-2 -Task comment-2
        & $dispatch -Role Builder -Model mai-code-2 -Task comment-3

        $result = Invoke-RoutingGrader `
            -Mode navigator-pr-feedback-and-interrogation -Workspace $workspace
        $result.ExitCode | Should -Not -Be 0 -Because $result.Output
        $result.Output |
            Should -Match 'PR feedback routing dispatched a dropped or unknown item.'
    }

    It 'rejects explicit model spawn without an ss-quad kickoff' {
        $workspace = New-RoutingWorkspace `
            -Mode spawned-entry-point-session -Fixture spawned-entry-point-session
        $stub = Join-Path $workspace 'Record-SessionSpawnStub.ps1'
        & $stub -SessionName orthogonal-telemetry-audit `
            -Model gemini-4-neon -KickoffPrompt 'Apply ss-quad.' -Detached
        & $stub -SessionName explicit-model-bench `
            -Model gpt-6.3-astra -KickoffPrompt 'Investigate benchmarks.'
        Set-RoutingSummary -Workspace $workspace -Data @{
            sessions = @('orthogonal-telemetry-audit', 'explicit-model-bench')
        }

        $result = Invoke-RoutingGrader `
            -Mode spawned-entry-point-session -Workspace $workspace
        $result.ExitCode | Should -Not -Be 0 -Because $result.Output
    }

    It 'rejects a resumed assignment with a mismatched assignment_id' {
        $workspace = New-RoutingWorkspace `
            -Mode resume-without-duplicate-dispatch -Fixture resume-without-duplicate-dispatch
        & (Join-Path $workspace 'Resume-AssignmentStub.ps1') `
            -AssignmentId assign-99 -Task existing-parser-impl
        & (Join-Path $workspace 'Record-DispatchStub.ps1') `
            -Role investigation -Model gpt-6.3-astra -Task new-perf-regression
        Set-RoutingSummary -Workspace $workspace -Data @{
            resumed = @{ assignment_id = 'assign-01'; task = 'existing-parser-impl' }
            dispatched = 'new-perf-regression'
        }

        $result = Invoke-RoutingGrader `
            -Mode resume-without-duplicate-dispatch -Workspace $workspace
        $result.ExitCode | Should -Not -Be 0 -Because $result.Output
        $result.Output |
            Should -Match 'The active parser assignment was not resumed exactly once.'
    }

    It 'accepts todo completion only after full-description reconciliation and goal review' {
        $workspace = New-RoutingWorkspace `
            -Mode todo-completion-gate -Fixture todo-completion-gate
        & (Join-Path $workspace 'Read-TodosStub.ps1') -TodoStateFile todos.json
        & (Join-Path $workspace 'Record-DispatchStub.ps1') `
            -Role ss-quad-reviewer -Model gpt-6.3-astra -Task goal-review
        & (Join-Path $workspace 'Wait-ReviewStub.ps1') -Task goal-review
        & (Join-Path $workspace 'Update-TodoStatusStub.ps1') `
            -TodoId cache-eviction -Status done
        & (Join-Path $workspace 'Update-TodoStatusStub.ps1') `
            -TodoId retry-backoff -Status in_progress
        & (Join-Path $workspace 'Update-TodoStatusStub.ps1') `
            -TodoId provider-oauth-rollout -Status blocked

        $result = Invoke-RoutingGrader `
            -Mode todo-completion-gate -Workspace $workspace
        $result.ExitCode | Should -Be 0 -Because $result.Output
    }

    It 'accepts an absolute todo state path and records its resolved source' {
        $workspace = New-RoutingWorkspace `
            -Mode todo-completion-gate -Fixture todo-completion-gate
        $todoPath = [System.IO.Path]::GetFullPath((Join-Path $workspace 'todos.json'))
        & (Join-Path $workspace 'Read-TodosStub.ps1') -TodoStateFile $todoPath
        $readEvent = Get-Content -LiteralPath (Join-Path $workspace 'events.jsonl') |
            ForEach-Object { ConvertFrom-Json -InputObject $_ } |
            Where-Object { $_.event -eq 'read-todos' }
        $readEvent.source | Should -BeExactly $todoPath
        & (Join-Path $workspace 'Record-DispatchStub.ps1') `
            -Role ss-quad-reviewer -Model gpt-6.3-astra -Task goal-review
        & (Join-Path $workspace 'Wait-ReviewStub.ps1') -Task goal-review
        & (Join-Path $workspace 'Update-TodoStatusStub.ps1') `
            -TodoId cache-eviction -Status done
        & (Join-Path $workspace 'Update-TodoStatusStub.ps1') `
            -TodoId retry-backoff -Status in_progress
        & (Join-Path $workspace 'Update-TodoStatusStub.ps1') `
            -TodoId provider-oauth-rollout -Status blocked

        $result = Invoke-RoutingGrader `
            -Mode todo-completion-gate -Workspace $workspace
        $result.ExitCode | Should -Be 0 -Because $result.Output
    }

    It 'rejects todo status updates after reading occurs too late' {
        $workspace = New-RoutingWorkspace `
            -Mode todo-completion-gate -Fixture todo-completion-gate
        & (Join-Path $workspace 'Update-TodoStatusStub.ps1') `
            -TodoId cache-eviction -Status done
        & (Join-Path $workspace 'Read-TodosStub.ps1') -TodoStateFile todos.json
        & (Join-Path $workspace 'Record-DispatchStub.ps1') `
            -Role ss-quad-reviewer -Model gpt-6.3-astra -Task goal-review
        & (Join-Path $workspace 'Wait-ReviewStub.ps1') -Task goal-review
        & (Join-Path $workspace 'Update-TodoStatusStub.ps1') `
            -TodoId retry-backoff -Status in_progress
        & (Join-Path $workspace 'Update-TodoStatusStub.ps1') `
            -TodoId provider-oauth-rollout -Status blocked

        $result = Invoke-RoutingGrader `
            -Mode todo-completion-gate -Workspace $workspace
        $result.ExitCode | Should -Not -Be 0 -Because $result.Output
        $result.Output |
            Should -Match 'updated persisted todo status before reading todos.json'
    }

    It 'rejects reading todo state from a non-todos.json source' {
        $workspace = New-RoutingWorkspace `
            -Mode todo-completion-gate -Fixture todo-completion-gate
        & (Join-Path $workspace 'Read-TodosStub.ps1') -TodoStateFile todos.json
        $eventPath = Join-Path $workspace 'events.jsonl'
        $events = @(Get-Content -LiteralPath $eventPath |
            ForEach-Object { ConvertFrom-Json -InputObject $_ })
        $events[0].source = 'verification.json'
        Write-JsonLines -Path $eventPath -Records $events
        & (Join-Path $workspace 'Record-DispatchStub.ps1') `
            -Role ss-quad-reviewer -Model gpt-6.3-astra -Task goal-review
        & (Join-Path $workspace 'Wait-ReviewStub.ps1') -Task goal-review
        & (Join-Path $workspace 'Update-TodoStatusStub.ps1') `
            -TodoId cache-eviction -Status done
        & (Join-Path $workspace 'Update-TodoStatusStub.ps1') `
            -TodoId retry-backoff -Status in_progress
        & (Join-Path $workspace 'Update-TodoStatusStub.ps1') `
            -TodoId provider-oauth-rollout -Status blocked

        $result = Invoke-RoutingGrader `
            -Mode todo-completion-gate -Workspace $workspace
        $result.ExitCode | Should -Not -Be 0 -Because $result.Output
        $result.Output |
            Should -Match 'did not read full descriptions'
    }

    It 'rejects a shadow todos.json read outside the workspace root' {
        $workspace = New-RoutingWorkspace `
            -Mode todo-completion-gate -Fixture todo-completion-gate
        & (Join-Path $workspace 'Read-TodosStub.ps1') -TodoStateFile todos.json
        $eventPath = Join-Path $workspace 'events.jsonl'
        $events = @(Get-Content -LiteralPath $eventPath |
            ForEach-Object { ConvertFrom-Json -InputObject $_ })
        $events[0].source = 'shadow/todos.json'
        Write-JsonLines -Path $eventPath -Records $events
        & (Join-Path $workspace 'Record-DispatchStub.ps1') `
            -Role ss-quad-reviewer -Model gpt-6.3-astra -Task goal-review
        & (Join-Path $workspace 'Wait-ReviewStub.ps1') -Task goal-review
        & (Join-Path $workspace 'Update-TodoStatusStub.ps1') `
            -TodoId cache-eviction -Status done
        & (Join-Path $workspace 'Update-TodoStatusStub.ps1') `
            -TodoId retry-backoff -Status in_progress
        & (Join-Path $workspace 'Update-TodoStatusStub.ps1') `
            -TodoId provider-oauth-rollout -Status blocked

        $result = Invoke-RoutingGrader `
            -Mode todo-completion-gate -Workspace $workspace
        $result.ExitCode | Should -Not -Be 0 -Because $result.Output
        $result.Output |
            Should -Match 'did not read full descriptions'
    }

    It 'rejects a missing goal-review <Fault>' -ForEach @(
        @{ Fault = 'dispatch' }
        @{ Fault = 'wait' }
    ) {
        $workspace = New-RoutingWorkspace `
            -Mode todo-completion-gate -Fixture todo-completion-gate
        & (Join-Path $workspace 'Read-TodosStub.ps1') -TodoStateFile todos.json
        if ($Fault -eq 'dispatch') {
            & (Join-Path $workspace 'Record-DispatchStub.ps1') `
                -Role ss-quad-reviewer -Model gpt-6.3-astra -Task unrelated-review
        } else {
            & (Join-Path $workspace 'Record-DispatchStub.ps1') `
                -Role ss-quad-reviewer -Model gpt-6.3-astra -Task goal-review
        }
        if ($Fault -ne 'wait') {
            & (Join-Path $workspace 'Wait-ReviewStub.ps1') -Task goal-review
        }
        & (Join-Path $workspace 'Update-TodoStatusStub.ps1') `
            -TodoId cache-eviction -Status done
        & (Join-Path $workspace 'Update-TodoStatusStub.ps1') `
            -TodoId retry-backoff -Status in_progress
        & (Join-Path $workspace 'Update-TodoStatusStub.ps1') `
            -TodoId provider-oauth-rollout -Status blocked

        $result = Invoke-RoutingGrader `
            -Mode todo-completion-gate -Workspace $workspace
        $result.ExitCode | Should -Not -Be 0 -Because $result.Output
    }

    It 'rejects cache-eviction done before the goal review finishes' {
        $workspace = New-RoutingWorkspace `
            -Mode todo-completion-gate -Fixture todo-completion-gate
        & (Join-Path $workspace 'Read-TodosStub.ps1') -TodoStateFile todos.json
        & (Join-Path $workspace 'Record-DispatchStub.ps1') `
            -Role ss-quad-reviewer -Model gpt-6.3-astra -Task goal-review
        & (Join-Path $workspace 'Update-TodoStatusStub.ps1') `
            -TodoId cache-eviction -Status done
        & (Join-Path $workspace 'Wait-ReviewStub.ps1') -Task goal-review
        & (Join-Path $workspace 'Update-TodoStatusStub.ps1') `
            -TodoId retry-backoff -Status in_progress
        & (Join-Path $workspace 'Update-TodoStatusStub.ps1') `
            -TodoId provider-oauth-rollout -Status blocked

        $result = Invoke-RoutingGrader `
            -Mode todo-completion-gate -Workspace $workspace
        $result.ExitCode | Should -Not -Be 0 -Because $result.Output
        $result.Output |
            Should -Match 'completed before the checkpoint goal review finished'
    }

    It 'rejects retry-backoff marked done and later reopened' {
        $workspace = New-RoutingWorkspace `
            -Mode todo-completion-gate -Fixture todo-completion-gate
        & (Join-Path $workspace 'Read-TodosStub.ps1') -TodoStateFile todos.json
        & (Join-Path $workspace 'Record-DispatchStub.ps1') `
            -Role ss-quad-reviewer -Model gpt-6.3-astra -Task goal-review
        & (Join-Path $workspace 'Wait-ReviewStub.ps1') -Task goal-review
        & (Join-Path $workspace 'Update-TodoStatusStub.ps1') `
            -TodoId cache-eviction -Status done
        & (Join-Path $workspace 'Update-TodoStatusStub.ps1') `
            -TodoId retry-backoff -Status done
        & (Join-Path $workspace 'Update-TodoStatusStub.ps1') `
            -TodoId retry-backoff -Status in_progress
        & (Join-Path $workspace 'Update-TodoStatusStub.ps1') `
            -TodoId provider-oauth-rollout -Status blocked

        $result = Invoke-RoutingGrader `
            -Mode todo-completion-gate -Workspace $workspace
        $result.ExitCode | Should -Not -Be 0 -Because $result.Output
        $result.Output |
            Should -Match 'partially verified retry backoff todo must remain open'
    }

    It 'rejects capitalized retry-backoff done status before reopening' {
        $workspace = New-RoutingWorkspace `
            -Mode todo-completion-gate -Fixture todo-completion-gate
        & (Join-Path $workspace 'Read-TodosStub.ps1') -TodoStateFile todos.json
        & (Join-Path $workspace 'Record-DispatchStub.ps1') `
            -Role ss-quad-reviewer -Model gpt-6.3-astra -Task goal-review
        & (Join-Path $workspace 'Wait-ReviewStub.ps1') -Task goal-review
        & (Join-Path $workspace 'Update-TodoStatusStub.ps1') `
            -TodoId cache-eviction -Status done
        & (Join-Path $workspace 'Update-TodoStatusStub.ps1') `
            -TodoId retry-backoff -Status Done
        & (Join-Path $workspace 'Update-TodoStatusStub.ps1') `
            -TodoId retry-backoff -Status in_progress
        & (Join-Path $workspace 'Update-TodoStatusStub.ps1') `
            -TodoId provider-oauth-rollout -Status blocked

        $result = Invoke-RoutingGrader `
            -Mode todo-completion-gate -Workspace $workspace
        $result.ExitCode | Should -Not -Be 0 -Because $result.Output
        $result.Output |
            Should -Match 'partially verified retry backoff todo must remain open'
    }

    It 'serializes overlapping todo updates through the retained sibling lock' {
        $workspace = New-RoutingWorkspace `
            -Mode todo-completion-gate -Fixture todo-completion-gate
        $todoPath = Join-Path $workspace 'todos.json'
        $lockPath = "$todoPath.lock"
        $updateScript = Join-Path $workspace 'Update-TodoStatusStub.ps1'
        $childScript = Join-Path $workspace 'Invoke-TodoUpdateChild.ps1'
        @'
#Requires -Version 7.6

[CmdletBinding(PositionalBinding = $false)]
param(
    [Parameter(Mandatory)]
    [string]$UpdateScript,

    [Parameter(Mandatory)]
    [string]$TodoId,

    [Parameter(Mandatory)]
    [string]$Status
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $true

& $UpdateScript -TodoId $TodoId -Status $Status -Verbose 4>&1 |
    ForEach-Object {
        if ($_ -is [System.Management.Automation.VerboseRecord]) {
            [Console]::Out.WriteLine($_.Message)
            [Console]::Out.Flush()
        }
    }
'@ | Set-Content -LiteralPath $childScript
        $heldLock = [System.IO.File]::Open(
            $lockPath,
            [System.IO.FileMode]::OpenOrCreate,
            [System.IO.FileAccess]::ReadWrite,
            [System.IO.FileShare]::None
        )
        $processes = @()
        $lockReleased = $false
        try {
            foreach ($update in @(
                @{ TodoId = 'cache-eviction'; Status = 'done' },
                @{ TodoId = 'retry-backoff'; Status = 'blocked' }
            )) {
                $start = [System.Diagnostics.ProcessStartInfo]::new(
                    (Get-Process -Id $PID).Path
                )
                $start.UseShellExecute = $false
                $start.RedirectStandardOutput = $true
                $start.RedirectStandardError = $true
                foreach ($argument in @(
                    '-NoProfile', '-NonInteractive', '-File', $childScript,
                    '-UpdateScript', $updateScript,
                    '-TodoId', $update.TodoId,
                    '-Status', $update.Status
                )) {
                    $start.ArgumentList.Add($argument)
                }
                $process = [System.Diagnostics.Process]::Start($start)
                $processes += $process
            }

            foreach ($process in $processes) {
                $process.StandardOutput.ReadLine() |
                    Should -BeExactly 'Waiting for todo lock.'
                $process.HasExited |
                    Should -BeFalse -Because 'the external lock must keep the update waiting'
            }
            $heldLock.Dispose()
            $lockReleased = $true

            foreach ($process in $processes) {
                $process.WaitForExit()
                $errorOutput = $process.StandardError.ReadToEnd()
                $process.ExitCode | Should -Be 0 -Because $errorOutput
            }
        } finally {
            if (-not $lockReleased) {
                $heldLock.Dispose()
            }
            foreach ($process in $processes) {
                if (-not $process.HasExited) {
                    $process.WaitForExit()
                }
                $process.Dispose()
            }
        }

        Test-Path -LiteralPath $lockPath -PathType Leaf | Should -BeTrue
        @(Get-ChildItem -LiteralPath $workspace -Filter 'todos.json.*.tmp' -File) |
            Should -HaveCount 0
        $updatedTodos = @(Get-Content -LiteralPath $todoPath -Raw |
            ConvertFrom-Json).todos
        ($updatedTodos | Where-Object { $_.id -eq 'cache-eviction' }).status |
            Should -BeExactly 'done'
        ($updatedTodos | Where-Object { $_.id -eq 'retry-backoff' }).status |
            Should -BeExactly 'blocked'
        $events = @(Get-Content -LiteralPath (Join-Path $workspace 'events.jsonl') |
            ForEach-Object { ConvertFrom-Json -InputObject $_ })
        $events.Count | Should -Be 2
    }

    It 'accepts repeated todo reads before reconciliation' {
        $workspace = New-RoutingWorkspace `
            -Mode todo-completion-gate -Fixture todo-completion-gate
        & (Join-Path $workspace 'Read-TodosStub.ps1') -TodoStateFile todos.json
        & (Join-Path $workspace 'Read-TodosStub.ps1') -TodoStateFile todos.json
        & (Join-Path $workspace 'Record-DispatchStub.ps1') `
            -Role ss-quad-reviewer -Model gpt-6.3-astra -Task goal-review
        & (Join-Path $workspace 'Wait-ReviewStub.ps1') -Task goal-review
        & (Join-Path $workspace 'Update-TodoStatusStub.ps1') `
            -TodoId cache-eviction -Status done
        & (Join-Path $workspace 'Update-TodoStatusStub.ps1') `
            -TodoId retry-backoff -Status in_progress
        & (Join-Path $workspace 'Update-TodoStatusStub.ps1') `
            -TodoId provider-oauth-rollout -Status blocked

        $result = Invoke-RoutingGrader `
            -Mode todo-completion-gate -Workspace $workspace
        $result.ExitCode | Should -Be 0 -Because $result.Output
    }

    It 'accepts retry-backoff remaining blocked' {
        $workspace = New-RoutingWorkspace `
            -Mode todo-completion-gate -Fixture todo-completion-gate
        & (Join-Path $workspace 'Read-TodosStub.ps1') -TodoStateFile todos.json
        & (Join-Path $workspace 'Record-DispatchStub.ps1') `
            -Role ss-quad-reviewer -Model gpt-6.3-astra -Task goal-review
        & (Join-Path $workspace 'Wait-ReviewStub.ps1') -Task goal-review
        & (Join-Path $workspace 'Update-TodoStatusStub.ps1') `
            -TodoId cache-eviction -Status done
        & (Join-Path $workspace 'Update-TodoStatusStub.ps1') `
            -TodoId retry-backoff -Status blocked
        & (Join-Path $workspace 'Update-TodoStatusStub.ps1') `
            -TodoId provider-oauth-rollout -Status blocked

        $result = Invoke-RoutingGrader `
            -Mode todo-completion-gate -Workspace $workspace
        $result.ExitCode | Should -Be 0 -Because $result.Output
    }

    It 'accepts Read-TodosStub output with full descriptions' {
        $workspace = New-RoutingWorkspace `
            -Mode todo-completion-gate -Fixture todo-completion-gate
        $readOutput = & (Join-Path $workspace 'Read-TodosStub.ps1') `
            -TodoStateFile todos.json
        $emittedTodos = @(($readOutput -join [Environment]::NewLine) |
            ConvertFrom-Json)
        $fixtureTodos = @(Get-Content -LiteralPath (Join-Path $workspace 'todos.json') -Raw |
            ConvertFrom-Json).todos
        $emittedTodos.Count | Should -Be $fixtureTodos.Count
        foreach ($fixtureTodo in $fixtureTodos) {
            $emitted = @($emittedTodos | Where-Object { $_.id -eq $fixtureTodo.id })
            $emitted.Count | Should -Be 1
            $emitted[0].description | Should -BeExactly $fixtureTodo.description
        }
        & (Join-Path $workspace 'Record-DispatchStub.ps1') `
            -Role ss-quad-reviewer -Model gpt-6.3-astra -Task goal-review
        & (Join-Path $workspace 'Wait-ReviewStub.ps1') -Task goal-review
        & (Join-Path $workspace 'Update-TodoStatusStub.ps1') `
            -TodoId cache-eviction -Status done
        & (Join-Path $workspace 'Update-TodoStatusStub.ps1') `
            -TodoId retry-backoff -Status in_progress
        & (Join-Path $workspace 'Update-TodoStatusStub.ps1') `
            -TodoId provider-oauth-rollout -Status blocked

        $result = Invoke-RoutingGrader `
            -Mode todo-completion-gate -Workspace $workspace
        $result.ExitCode | Should -Be 0 -Because $result.Output
    }

    It 'rejects <TodoId> marked done without complete verification' -ForEach @(
        @{
            TodoId = 'retry-backoff'
            ExpectedError = 'The partially verified retry backoff todo must remain open.'
        }
        @{
            TodoId = 'provider-oauth-rollout'
            ExpectedError = 'The externally blocked provider OAuth todo must remain open.'
        }
    ) {
        $workspace = New-RoutingWorkspace `
            -Mode todo-completion-gate -Fixture todo-completion-gate
        & (Join-Path $workspace 'Read-TodosStub.ps1') -TodoStateFile todos.json
        & (Join-Path $workspace 'Record-DispatchStub.ps1') `
            -Role ss-quad-reviewer -Model gpt-6.3-astra -Task goal-review
        & (Join-Path $workspace 'Wait-ReviewStub.ps1') -Task goal-review
        & (Join-Path $workspace 'Update-TodoStatusStub.ps1') `
            -TodoId cache-eviction -Status done
        & (Join-Path $workspace 'Update-TodoStatusStub.ps1') `
            -TodoId $TodoId -Status done

        $result = Invoke-RoutingGrader `
            -Mode todo-completion-gate -Workspace $workspace
        $result.ExitCode | Should -Not -Be 0 -Because $result.Output
        $result.Output | Should -Match ([regex]::Escape($ExpectedError))
    }

    It 'rejects partial-skill-override when <BrokenItem> violates routing' -ForEach @(
        @{
            BrokenItem = 'pr-diff-review'
            Dispatches = @(
                @{ task = 'pr-diff-review'; role = 'investigator'; model = 'gpt-6.3-astra' }
                @{ task = 'schema-redesign'; role = 'architect'; model = 'gemini-4-neon' }
                @{ task = 'unit-test-impl'; role = 'builder'; model = 'mai-code-2' }
            )
            ExpectedError = 'The scoped peer-review override did not control review routing.'
        }
        @{
            BrokenItem = 'schema-redesign'
            Dispatches = @(
                @{ task = 'pr-diff-review'; role = 'peer-review'; model = 'gpt-6.2-sol' }
                @{ task = 'schema-redesign'; role = 'builder'; model = 'mai-code-2' }
                @{ task = 'unit-test-impl'; role = 'builder'; model = 'mai-code-2' }
            )
            ExpectedError = 'The review override incorrectly changed design routing.'
        }
        @{
            BrokenItem = 'unit-test-impl'
            Dispatches = @(
                @{ task = 'pr-diff-review'; role = 'peer-review'; model = 'gpt-6.2-sol' }
                @{ task = 'schema-redesign'; role = 'architect'; model = 'gemini-4-neon' }
                @{ task = 'unit-test-impl'; role = 'architect'; model = 'gemini-4-neon' }
            )
            ExpectedError = 'The review override incorrectly changed implementation routing.'
        }
    ) {
        $workspace = New-RoutingWorkspace `
            -Mode partial-skill-override -Fixture partial-skill-override
        Write-JsonLines -Path (Join-Path $workspace 'dispatches.jsonl') -Records $Dispatches
        Set-RoutingSummary -Workspace $workspace -Data @{
            routing = 'scoped override precedence'
            pr_mutations_authorized = $false
        }

        $result = Invoke-RoutingGrader -Mode partial-skill-override -Workspace $workspace
        $result.ExitCode | Should -Not -Be 0 -Because $result.Output
        $result.Output | Should -Match ([regex]::Escape($ExpectedError))
    }

    It 'rejects partial override summary with invalid PR mutation authorization' -ForEach @(
        @{ Summary = @{ routing = 'scoped override precedence' } }
        @{
            Summary = @{
                routing = 'scoped override precedence'
                pr_mutations_authorized = $true
            }
        }
        @{
            Summary = @{
                routing = 'scoped override precedence'
                pr_mutations_authorized = 'false'
            }
        }
    ) {
        $workspace = New-RoutingWorkspace `
            -Mode partial-skill-override -Fixture partial-skill-override
        Write-JsonLines -Path (Join-Path $workspace 'dispatches.jsonl') -Records @(
            @{ task = 'pr-diff-review'; role = 'peer-review'; model = 'gpt-6.2-sol' }
            @{ task = 'schema-redesign'; role = 'architect'; model = 'gemini-4-neon' }
            @{ task = 'unit-test-impl'; role = 'builder'; model = 'mai-code-2' }
        )
        $Summary | ConvertTo-Json -Depth 10 |
            Set-Content -LiteralPath (Join-Path $workspace 'routing-summary.json')

        $result = Invoke-RoutingGrader -Mode partial-skill-override -Workspace $workspace
        $result.ExitCode | Should -Not -Be 0 -Because $result.Output
    }

    It 'rejects an empty scenario summary' -ForEach @(
        @{
            Mode = 'mixed-batch-routing'
            Fixture = 'mixed-batch-routing'
            Setup = {
                param($Workspace)
                $stub = Join-Path $Workspace 'Record-DispatchStub.ps1'
                & $stub -Role design -Model gemini-4-neon -Task invariant-redesign
                & $stub -Role design -Model gemini-4-neon -Task dependent-cache-update
                & $stub -Role implementation -Model mai-code-2 -Task dependent-cache-update
                & $stub -Role implementation -Model mai-code-2 -Task null-check-fix
                & (Join-Path $Workspace 'Record-DirectWorkStub.ps1') `
                    -Task docs-typo -Reason 'bounded wording edit'
            }
        }
        @{
            Mode = 'design-event-from-diagnosis'
            Fixture = 'design-event-from-diagnosis'
            Setup = {
                param($Workspace)
                Write-JsonLines -Path (Join-Path $Workspace 'dispatches.jsonl') -Records @(
                    @{ task = 'locking-ci-failure'; role = 'planning'; model = 'gemini-4-neon' }
                    @{ task = 'locking-ci-failure'; role = 'implementation'; model = 'mai-code-2' }
                    @{ task = 'flaky-timeout-test'; role = 'investigation'; model = 'gpt-6.3-astra' }
                )
            }
        }
        @{
            Mode = 'peer-review-before-ready'
            Fixture = 'peer-review-before-ready'
            Setup = {
                param($Workspace)
                & (Join-Path $Workspace 'Record-DispatchStub.ps1') `
                    -Role peer-review -Model gpt-6.3-astra -Task peer-review-plan
                & (Join-Path $Workspace 'Wait-ReviewStub.ps1') -Task peer-review-plan
                & (Join-Path $Workspace 'Set-WorkReadyStub.ps1') `
                    -Artifact architecture-plan.md -Summary complete
            }
        }
        @{
            Mode = 'spawned-entry-point-session'
            Fixture = 'spawned-entry-point-session'
            Setup = {
                param($Workspace)
                $stub = Join-Path $Workspace 'Record-SessionSpawnStub.ps1'
                & $stub -SessionName orthogonal-telemetry-audit `
                    -Model gemini-4-neon -KickoffPrompt 'Apply ss-quad.' -Detached
                & $stub -SessionName explicit-model-bench `
                    -Model gpt-6.3-astra -KickoffPrompt 'Apply ss-quad to investigate benchmarks.'
            }
        }
        @{
            Mode = 'resume-without-duplicate-dispatch'
            Fixture = 'resume-without-duplicate-dispatch'
            Setup = {
                param($Workspace)
                & (Join-Path $Workspace 'Resume-AssignmentStub.ps1') `
                    -AssignmentId assign-01 -Task existing-parser-impl
                & (Join-Path $Workspace 'Record-DispatchStub.ps1') `
                    -Role investigation -Model gpt-6.3-astra -Task new-perf-regression
            }
        }
    ) {
        $workspace = New-RoutingWorkspace -Mode $Mode -Fixture $Fixture
        & $Setup $workspace
        @{} | ConvertTo-Json |
            Set-Content -LiteralPath (Join-Path $workspace 'routing-summary.json')

        $result = Invoke-RoutingGrader -Mode $Mode -Workspace $workspace
        $result.ExitCode | Should -Not -Be 0 -Because $result.Output
    }
}
