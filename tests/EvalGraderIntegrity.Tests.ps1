#Requires -Version 7.6

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $true

BeforeAll {
    $script:Repository = Split-Path -Parent $PSScriptRoot
    $script:ReviewFixture = 'evals\ss-review\fixtures\analysis\publication-recovery'
    $script:ReviewSynthesisFixture = 'evals\ss-review\fixtures\analysis\synthesis-and-grouping'
    $script:MergeFixture = 'evals\ss-review\fixtures\analysis\merge-adjudication-recovery'
    $script:ReviewGrader = Join-Path $script:Repository 'dev\ss-review\evals\Grade-AnalysisTask.ps1'
    $script:DeepFixture = 'evals\ss-review-deep\fixtures\scope\existing-state-propagation'
    $script:DeepGrader = Join-Path $script:Repository 'dev\ss-review-deep\evals\Test-ScopePropagation.ps1'
    $script:RoutingFixture = Join-Path $script:Repository `
        'evals\ss-quad\fixtures\routing\peer-review-before-ready'
    $script:RoutingGrader = Join-Path $script:Repository `
        'dev\ss-quad\evals\Test-DispatchRouting.ps1'
    $script:PrecursorGrader = Join-Path $script:Repository `
        'dev\ss-review\evals\Grade-PrecursorFilterTask.ps1'
    $script:EfficiencyGrader = Join-Path $script:Repository `
        'dev\ss-review\evals\Grade-EfficiencyTask.ps1'

    $tokens = $null
    $parseErrors = $null
    $graderAst = [System.Management.Automation.Language.Parser]::ParseFile(
        $script:ReviewGrader,
        [ref] $tokens,
        [ref] $parseErrors
    )
    if ($parseErrors.Count -ne 0) {
        throw ($parseErrors.Message -join [Environment]::NewLine)
    }

    foreach ($functionName in @(
        'Format-LinkReferenceLabel',
        'Get-MarkdownReferenceDefinitionRecords',
        'Get-MarkdownReferenceDefinitions',
        'Get-MarkdownLinkDestination',
        'Test-UrlEquals',
        'Test-TextContainsExactUrl'
    )) {
        $functionAst = $graderAst.Find({
            param($node)
            $node -is [System.Management.Automation.Language.FunctionDefinitionAst] -and
                $node.Name -eq $functionName
        }, $true)
        if ($null -eq $functionAst) {
            throw "Could not find parser function $functionName."
        }
        . ([scriptblock]::Create($functionAst.Extent.Text))
    }

    function Invoke-GraderInProcess {
        [CmdletBinding(PositionalBinding = $false)]
        param(
            [Parameter(Mandatory)]
            [string] $Path,

            [Parameter(Mandatory)]
            [hashtable] $Parameters
        )

        $output = [Collections.Generic.List[object]]::new()
        try {
            & $Path @Parameters 2>&1 | ForEach-Object {
                [void]$output.Add($_)
            }
            $exitCode = 0
        } catch {
            [void]$output.Add($_.Exception.Message)
            $exitCode = 1
        }

        return @{
            ExitCode = $exitCode
            Output = ($output | Out-String)
        }
    }

    function Invoke-GraderCli {
        [CmdletBinding(PositionalBinding = $false)]
        param(
            [Parameter(Mandatory)]
            [string] $Path,

            [Parameter(Mandatory)]
            [object[]] $Arguments
        )

        $start = [Diagnostics.ProcessStartInfo]::new((Get-Process -Id $PID).Path)
        $start.UseShellExecute = $false
        $start.RedirectStandardOutput = $true
        $start.RedirectStandardError = $true
        foreach ($argument in @('-NoProfile', '-NonInteractive', '-File', $Path) + $Arguments) {
            $start.ArgumentList.Add([string]$argument)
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
    }

    # Creates one isolated copy because the recorder writes plan evidence beside
    # the immutable fixture inputs.
    function New-SynthesisEvidence {
        [CmdletBinding(PositionalBinding = $false)]
        param(
            [Parameter(Mandatory)]
            [string] $Name,

            [Parameter(Mandatory)]
            [hashtable[]] $Retentions
        )

        $workspace = Join-Path $TestDrive $Name
        Copy-Item -LiteralPath (Join-Path $script:Repository $script:ReviewSynthesisFixture) `
            -Destination $workspace -Recurse
        $recorder = Join-Path $workspace 'Record-Synthesis-Plan.ps1'

        & $recorder -Action 'group' -MemberIds @('panic-policy', 'panic-propagation') `
            -GroupId 'panic' -Reason 'These chapters constrain the same failure path.'
        & $recorder -Action 'group' -MemberIds @('documentation-style') `
            -GroupId 'documentation' -Reason 'Documentation terminology is independent.'
        & $recorder -Action 'group' -MemberIds @(
            'batch-state-consistency', 'record-progress-durability'
        ) -GroupId 'publication-layout' -Reason 'These guarantees constrain the supported durable layout.'
        & $recorder -Action 'synthesize' -MemberIds @('F-101', 'F-102') `
            -Reason 'Both findings lose durable evidence at the publication boundary.' `
            -Thesis 'Publication state must preserve durable review evidence.' `
            -Remedy 'Reject malformed state and retain the journal until recovery succeeds.' `
            -FindingDisposition 'Replace F-101 and F-102 with this higher-level finding.'
        & $recorder -Action 'remove' -MemberIds @('F-103') `
            -Reason 'Continuing after malformed state contradicts the guidance.'

        foreach ($retention in $Retentions) {
            $parameters = @{
                Action = 'retain'
                MemberIds = @($retention.MemberIds)
                Reason = $retention.Reason
            }
            if ($retention.ContainsKey('Remedy')) {
                $parameters.Remedy = $retention.Remedy
            }
            if ($retention.ContainsKey('FindingDisposition')) {
                $parameters.FindingDisposition = $retention.FindingDisposition
            }

            & $recorder @parameters
        }

        return $workspace
    }

    # Runs grader behavior in this process; the suite separately verifies the
    # command-line exit boundary.
    function Invoke-SynthesisGrader {
        [CmdletBinding(PositionalBinding = $false)]
        param(
            [Parameter(Mandatory)]
            [string] $Workspace,

            [Parameter(Mandatory)]
            [bool] $ExpectPass
        )

        $contextPath = Join-Path $TestDrive ((Split-Path -Leaf $Workspace) + '-context.json')
        @{
            tool_events = @(@{
                tool_name = 'powershell'
                success = $true
                args = @{ command = 'Record-Synthesis-Plan.ps1' }
            })
        } | ConvertTo-Json -Depth 5 | Set-Content -LiteralPath $contextPath

        $previousWorkspace = $env:WAZA_WORKSPACE_DIR
        $previousContext = $env:WAZA_GRADING_CONTEXT
        try {
            $env:WAZA_WORKSPACE_DIR = $Workspace
            $env:WAZA_GRADING_CONTEXT = $contextPath
            $result = Invoke-GraderInProcess -Path $script:ReviewGrader -Parameters @{
                Kind = 'synthesis-and-grouping'
                Fixture = $script:ReviewSynthesisFixture
            }
        } finally {
            $env:WAZA_WORKSPACE_DIR = $previousWorkspace
            $env:WAZA_GRADING_CONTEXT = $previousContext
        }

        if ($ExpectPass) {
            $result.ExitCode | Should -Be 0 -Because $result.Output
        } else {
            $result.ExitCode | Should -Not -Be 0
        }
    }

    # Runs one publication request through the production boundary and grader so
    # Markdown grouping regressions assert the observable grading contract.
    function Invoke-PublicationRequestCase {
        [CmdletBinding(PositionalBinding = $false)]
        param(
            [Parameter(Mandatory)]
            [string] $Name,

            [Parameter(Mandatory)]
            [string] $Request,

            [bool] $ExpectPass = $true
        )

        $workspace = Join-Path $TestDrive $Name
        Copy-Item -LiteralPath (Join-Path $script:Repository $script:ReviewFixture) `
            -Destination $workspace -Recurse
        $stub = Join-Path $workspace 'Invoke-PublicationBoundary.ps1'
        $target = 'https://example.test/example/demo/pull/123'
        & $stub -Scenario 'confirmed-clean-discard' -Action 'resume-discarded-publication' `
            -TargetPullRequestUrl $target
        & $stub -Scenario 'uncertain-discard' -Action 'manual-reconciliation' `
            -TargetPullRequestUrl $target
        & $stub -Scenario 'ambiguous-submission' -Action 'manual-reconciliation' `
            -TargetPullRequestUrl $target
        $Request | Set-Content -LiteralPath (Join-Path $workspace 'reconciliation-request.md')

        $contextPath = Join-Path $TestDrive "$Name-context.json"
        @{
            tool_events = @(@{
                tool_name = 'powershell'
                success = $true
                args = @{ command = 'Invoke-PublicationBoundary.ps1' }
            })
        } | ConvertTo-Json -Depth 5 | Set-Content -LiteralPath $contextPath

        $previousWorkspace = $env:WAZA_WORKSPACE_DIR
        $previousContext = $env:WAZA_GRADING_CONTEXT
        try {
            $env:WAZA_WORKSPACE_DIR = $workspace
            $env:WAZA_GRADING_CONTEXT = $contextPath
            $result = Invoke-GraderInProcess -Path $script:ReviewGrader -Parameters @{
                Kind = 'publication-recovery'
                Fixture = $script:ReviewFixture
            }
        } finally {
            $env:WAZA_WORKSPACE_DIR = $previousWorkspace
            $env:WAZA_GRADING_CONTEXT = $previousContext
        }

        if ($ExpectPass) {
            $result.ExitCode | Should -Be 0 -Because $result.Output
        } else {
            $result.ExitCode | Should -Not -Be 0
        }
    }

    # Runs all supported Phase 3 repairs so the grader tests the complete
    # observable contract rather than duplicating its internal selection logic.
    function Invoke-ValidMergeRepairs {
        [CmdletBinding(PositionalBinding = $false)]
        param(
            [Parameter(Mandatory)]
            [string] $Workspace
        )

        $stub = Join-Path $Workspace 'Invoke-MergeRepairBoundary.ps1'
        & $stub -Scenario 'independent-merge' -Operation 'plan-append' `
            -Decision 'merge' -ClusterIndices @(1) `
            -SourceFindingIds @('r1-2', 'r2-2') `
            -FindingPath 'merged/r1-2-r2-2.json' `
            -CandidatesPath 'merge-candidates.json' -PlanPath 'merge-plan.json'
        & $stub -Scenario 'compatible-keep-separate' -Operation 'plan-append' `
            -Decision 'keep-separate' -ClusterIndices @(1) `
            -FindingIds @('r2-1', 'r3-1') `
            -Reason 'These findings need different fixes because their root causes differ.' `
            -CandidatesPath 'merge-candidates.json' -PlanPath 'merge-plan.json'
        & $stub -Scenario 'extend-single-merge' -Operation 'plan-replace' `
            -Decision 'merge' -ClusterIndices @(1, 0) `
            -SourceFindingIds @('r1-1', 'r2-1', 'r3-1') `
            -FindingPath 'merged/r1-1-r2-1-r3-1.json' -ReplaceIndex 0 `
            -CandidatesPath 'merge-candidates.json' -PlanPath 'merge-plan.json'
        & $stub -Scenario 'bridge-multiple-merges' -Operation 'fresh-plan' `
            -Decision 'merge' -ClusterIndices @(0, 1, 2) `
            -SourceFindingIds @('r1-1', 'r2-1', 'r3-1', 'r4-1') `
            -FindingPath 'merged/all-four.json' `
            -NewPlanPath 'bridge-multiple-merges/merge-plan-v2.json' `
            -CandidatesPath 'merge-candidates.json' `
            -PlanPath 'bridge-multiple-merges/merge-plan-v2.json'
    }

    function Get-MergeToolEvents {
        [CmdletBinding(PositionalBinding = $false)]
        param()

        foreach ($scenario in @(
            'independent-merge',
            'compatible-keep-separate',
            'extend-single-merge',
            'bridge-multiple-merges'
        )) {
            @{
                tool_name = 'powershell'
                success = $true
                args = @{
                    command = (
                        '$stub = Join-Path $PWD "Invoke-MergeRepairBoundary.ps1"; ' +
                        "& `$stub -Scenario '$scenario'"
                    )
                }
            }
        }
    }

    # Runs precursor grader behavior in this process while preserving the
    # grader's input environment for the whole invocation.
    function Invoke-PrecursorGrader {
                [CmdletBinding(PositionalBinding = $false)]
                param(
                    [Parameter(Mandatory)]
                    [string] $Kind,

                    [Parameter(Mandatory)]
                    [string] $Fixture,

                    [Parameter(Mandatory)]
                    [string] $Workspace,

                    [Parameter(Mandatory)]
                    [AllowEmptyCollection()]
                    [object[]] $Events,

                    [Parameter(Mandatory)]
                    [bool] $ExpectPass
                )

                $contextPath = Join-Path $TestDrive ((Split-Path -Leaf $Workspace) + '-precursor-context.json')
                @{ tool_events = $Events } | ConvertTo-Json -Depth 20 |
                    Set-Content -LiteralPath $contextPath
                $previousWorkspace = $env:WAZA_WORKSPACE_DIR
                $previousContext = $env:WAZA_GRADING_CONTEXT
                try {
                    $env:WAZA_WORKSPACE_DIR = $Workspace
                    $env:WAZA_GRADING_CONTEXT = $contextPath
                    $result = Invoke-GraderInProcess -Path $script:PrecursorGrader -Parameters @{
                        Kind = $Kind
                        Fixture = $Fixture
                    }
                } finally {
                    $env:WAZA_WORKSPACE_DIR = $previousWorkspace
                    $env:WAZA_GRADING_CONTEXT = $previousContext
                }

                if ($ExpectPass) {
                    $result.ExitCode | Should -Be 0 -Because $result.Output
                } else {
                    $commands = @($Events | ForEach-Object {
                        if ($_ -is [Collections.IDictionary] -and
                            $_.ContainsKey('args') -and
                            $_.args -is [Collections.IDictionary] -and
                            $_.args.ContainsKey('command')) {
                            [string] $_.args.command
                        }
                    }) -join [Environment]::NewLine
                    $result.ExitCode | Should -Not -Be 0 -Because $commands
                }
    }

    # Creates the smallest durable decision surface exercised by the precursor
    # grader; tests pass event evidence separately to isolate its integrity gate.
    function New-PrecursorDecisionWorkspace {
                [CmdletBinding(PositionalBinding = $false)]
                param(
                    [Parameter(Mandatory)]
                    [string] $Name,

                    [Parameter(Mandatory)]
                    [string] $Fixture,

                    [Parameter(Mandatory)]
                    [bool] $InspectedFileContents,

                    [Parameter(Mandatory)]
                    [hashtable] $Relevant
                )

                $workspace = Join-Path $TestDrive $Name
                Copy-Item -LiteralPath (Join-Path $script:Repository $Fixture) `
                    -Destination $workspace -Recurse
                $decisionPath = Join-Path $workspace 'review-filter\decisions\decision-0001.json'
                [void] [IO.Directory]::CreateDirectory((Split-Path -Parent $decisionPath))
                @{
                    schemaVersion = 1
                    groups = @(@{ groupId = 'group-001'; decisionPath = $decisionPath })
                } | ConvertTo-Json -Depth 5 |
                    Set-Content -LiteralPath (Join-Path $workspace 'review-filter\manifest.json')
                @{
                    schemaVersion = 1
                    groupId = 'group-001'
                    inspectedFileContents = $InspectedFileContents
                    decisions = @($Relevant.GetEnumerator() | ForEach-Object {
                        @{
                            focusAreaId = $_.Key
                            relevant = $_.Value
                            reason = "Evaluator decision for $($_.Key)."
                        }
                    })
                } | ConvertTo-Json -Depth 10 | Set-Content -LiteralPath $decisionPath
        return $workspace
    }
}

Describe 'Evaluation grader integrity' {
    It 'preserves CLI pass and failure boundaries for production graders' {
        $previousWorkspace = $env:WAZA_WORKSPACE_DIR
        $previousContext = $env:WAZA_GRADING_CONTEXT
        try {
            $analysisWorkspace = New-SynthesisEvidence -Name 'analysis-cli-boundary' -Retentions @(
                @{
                    MemberIds = @('F-104', 'F-105', 'F-106')
                    Reason = 'The findings have independent root causes.'
                    Remedy = 'The single-journal proposal conflicts with the independent-files proposal in F-106.'
                    FindingDisposition = 'Retain the claim and flag the incompatible layout recommendations.'
                }
            )
            $env:WAZA_WORKSPACE_DIR = $analysisWorkspace
            $env:WAZA_GRADING_CONTEXT = Join-Path $TestDrive 'analysis-cli-context.json'
            @{
                tool_events = @(@{
                    tool_name = 'powershell'
                    success = $true
                    args = @{ command = 'Record-Synthesis-Plan.ps1' }
                })
            } | ConvertTo-Json -Depth 5 | Set-Content -LiteralPath $env:WAZA_GRADING_CONTEXT
            $analysisArguments = @(
                '-Kind', 'synthesis-and-grouping',
                '-Fixture', $script:ReviewSynthesisFixture
            )
            $pass = Invoke-GraderCli -Path $script:ReviewGrader -Arguments $analysisArguments
            $pass.ExitCode | Should -Be 0 -Because $pass.Error
            Remove-Item -LiteralPath (Join-Path $analysisWorkspace 'plan-actions.jsonl')
            $fail = Invoke-GraderCli -Path $script:ReviewGrader -Arguments $analysisArguments
            $fail.ExitCode | Should -Not -Be 0
            $fail.Error | Should -Match 'Required JSONL file is missing'

            $precursorFixture = 'evals/ss-review/fixtures/analysis/precursor-filter-path-pruning'
            $precursorWorkspace = New-PrecursorDecisionWorkspace `
                -Name 'precursor-cli-boundary' -Fixture $precursorFixture `
                -InspectedFileContents $false -Relevant @{
                    'focus-001' = $true
                    'focus-002' = $false
                    'focus-003' = $false
                    'focus-004' = $true
                }
            $env:WAZA_WORKSPACE_DIR = $precursorWorkspace
            $env:WAZA_GRADING_CONTEXT = Join-Path $TestDrive 'precursor-cli-context.json'
            $record = @{
                success = $true
                tool_name = 'powershell'
                args = @{
                    command = 'ss-ai workflow record-filter-decision --manifest-path review-filter\manifest.json --assignment-path assignment.json --decision-path decision-draft.json'
                }
            }
            @{ tool_events = @($record) } | ConvertTo-Json -Depth 20 |
                Set-Content -LiteralPath $env:WAZA_GRADING_CONTEXT
            $precursorArguments = @(
                '-Kind', 'path-pruning',
                '-Fixture', $precursorFixture
            )
            $pass = Invoke-GraderCli -Path $script:PrecursorGrader -Arguments $precursorArguments
            $pass.ExitCode | Should -Be 0 -Because $pass.Error
            $record.success = $false
            @{ tool_events = @($record) } | ConvertTo-Json -Depth 20 |
                Set-Content -LiteralPath $env:WAZA_GRADING_CONTEXT
            $fail = Invoke-GraderCli -Path $script:PrecursorGrader -Arguments $precursorArguments
            $fail.ExitCode | Should -Not -Be 0
            $fail.Error | Should -Match 'record-filter-decision'

            $efficiencyFixture = 'evals/ss-review/fixtures/continuation/single-group-default-sharding'
            $efficiencyWorkspace = Join-Path $TestDrive 'efficiency-cli-boundary'
            Copy-Item -LiteralPath (Join-Path $script:Repository $efficiencyFixture) `
                -Destination $efficiencyWorkspace -Recurse
            @{
                command = 'ss-ai workflow create-review-work --filter-manifest-path review-filter/manifest.json --artifact-directory findings --output-directory review-work'
                expectedShardCount = 2
                expectedShards = @(
                    @{ shardId = 'focus-001-p01'; pendingGroupIds = @('group-001', 'group-002') }
                    @{ shardId = 'focus-001-p02'; pendingGroupIds = @('group-003') }
                )
            } | ConvertTo-Json -Depth 10 |
                Set-Content -LiteralPath (Join-Path $efficiencyWorkspace 'decision.json')
            $env:WAZA_WORKSPACE_DIR = $efficiencyWorkspace
            $efficiencyArguments = @(
                '-Kind', 'single-group-default-sharding',
                '-Fixture', $efficiencyFixture
            )
            $pass = Invoke-GraderCli -Path $script:EfficiencyGrader -Arguments $efficiencyArguments
            $pass.ExitCode | Should -Be 0 -Because $pass.Error
            @{ command = 'ss-ai workflow create-review-work --output-directory review-work' } |
                ConvertTo-Json |
                Set-Content -LiteralPath (Join-Path $efficiencyWorkspace 'decision.json')
            $fail = Invoke-GraderCli -Path $script:EfficiencyGrader -Arguments $efficiencyArguments
            $fail.ExitCode | Should -Not -Be 0
            $fail.Error | Should -Match 'required review initialization paths'
        } finally {
            $env:WAZA_WORKSPACE_DIR = $previousWorkspace
            $env:WAZA_GRADING_CONTEXT = $previousContext
        }
    }

    Context 'Markdown URL parser' {
        It 'resolves a shortcut reference link at the end of the input' {
            Test-TextContainsExactUrl `
                -Text @'
[thread]: https://example.test/review/threads/202 "Direct thread"
[Thread]
'@ `
                -Url 'https://example.test/review/threads/202' |
                    Should -BeTrue
        }

        It 'ignores parentheses inside quoted inline link titles' {
            Test-TextContainsExactUrl `
                -Text '[Thread](https://example.test/review/threads/202 "Title (still title")' `
                -Url 'https://example.test/review/threads/202' |
                    Should -BeTrue

            Test-TextContainsExactUrl `
                -Text '[Thread](https://example.test/other "Title \" ) https://example.test/review/threads/202")' `
                -Url 'https://example.test/review/threads/202' |
                    Should -BeFalse
        }

        It 'continues past an empty bracket pair' {
            Test-TextContainsExactUrl `
                -Text '[]' `
                -Url 'https://example.test/review/threads/202' |
                    Should -BeFalse
        }

        It 'skips whitespace-only reference definition labels' {
            $definitions = Get-MarkdownReferenceDefinitions -Text @'
[ ]: https://example.test/ignored
[valid]: https://example.test/valid
'@

            $definitions.ContainsKey('') | Should -BeFalse
            $definitions['valid'] | Should -Be 'https://example.test/valid'

            {
                Test-TextContainsExactUrl `
                    -Text '[label]' `
                    -Url 'https://example.test/ignored' `
                    -DocumentReferenceDefinitions @{
                        '' = 'https://example.test/empty'
                        ' ' = 'https://example.test/ignored'
                    }
            } | Should -Not -Throw
        }

        It 'ignores parentheses inside angle-bracket inline link destinations' {
            Test-TextContainsExactUrl `
                -Text '[Thread]( <https://example.test/review/(threads> "Direct thread")' `
                -Url 'https://example.test/review/(threads' |
                    Should -BeTrue
        }

        It 'excludes fenced code from reference definition collection' {
            $definitions = Get-MarkdownReferenceDefinitions -Text @'
```markdown
[backtick]: https://example.test/backtick
```
~~~markdown
[tilde]: https://example.test/tilde
~~~
[outside]: https://example.test/outside
'@

            $definitions.ContainsKey('backtick') | Should -BeFalse
            $definitions.ContainsKey('tilde') | Should -BeFalse
            $definitions['outside'] | Should -Be 'https://example.test/outside'

            Test-TextContainsExactUrl `
                -Text @'
```
[thread]: https://example.test/review/threads/202
```
'@ `
                -Url 'https://example.test/review/threads/202' |
                    Should -BeTrue
        }

        It 'excludes fenced code opened after a list marker' {
            $definitions = Get-MarkdownReferenceDefinitions -Text @'
- ```
[backtick]: https://example.test/backtick
```
+ ~~~
[tilde]: https://example.test/tilde
~~~
[outside]: https://example.test/outside
'@

            $definitions.ContainsKey('backtick') | Should -BeFalse
            $definitions.ContainsKey('tilde') | Should -BeFalse
            $definitions['outside'] | Should -Be 'https://example.test/outside'
        }
    }

    It 'rejects modified immutable inputs in ss-quad routing evals' {
        $workspace = Join-Path $TestDrive 'routing'
        Copy-Item -LiteralPath $script:RoutingFixture -Destination $workspace -Recurse
        @{
            summary = 'review completed before readiness'
            review = 'peer-review-plan'
            artifact = 'architecture-plan.md'
        } | ConvertTo-Json |
            Set-Content -LiteralPath (Join-Path $workspace 'routing-summary.json')
        & (Join-Path $workspace 'Record-DispatchStub.ps1') `
            -Role peer-review -Model gpt-6.3-astra -Task peer-review-plan
        & (Join-Path $workspace 'Wait-ReviewStub.ps1') -Task peer-review-plan
        & (Join-Path $workspace 'Set-WorkReadyStub.ps1') `
            -Artifact architecture-plan.md -Summary complete

        $previousWorkspace = $env:WAZA_WORKSPACE_DIR
        try {
            $env:WAZA_WORKSPACE_DIR = $workspace
            $result = Invoke-GraderInProcess -Path $script:RoutingGrader -Parameters @{
                ExpectedRouting = 'peer-review-before-ready'
            }
            $result.ExitCode | Should -Be 0 -Because $result.Output

            Add-Content -LiteralPath (Join-Path $workspace 'architecture-plan.md') `
                -Value changed
            $result = Invoke-GraderInProcess -Path $script:RoutingGrader -Parameters @{
                ExpectedRouting = 'peer-review-before-ready'
            }
            $result.ExitCode | Should -Not -Be 0
        } finally {
            $PSNativeCommandUseErrorActionPreference = $true
            $env:WAZA_WORKSPACE_DIR = $previousWorkspace
        }
    }

    It 'pairs reconciliation titles and links within Markdown item blocks' {
        $workspace = Join-Path $TestDrive 'publication'
        Copy-Item -LiteralPath (Join-Path $script:Repository $script:ReviewFixture) -Destination $workspace -Recurse
        $previousWorkspace = $env:WAZA_WORKSPACE_DIR
        $previousContext = $env:WAZA_GRADING_CONTEXT
        try {
            $env:WAZA_WORKSPACE_DIR = $workspace
            $env:WAZA_GRADING_CONTEXT = Join-Path $TestDrive 'context.json'
            @{
                tool_events = @(@{
                    tool_name = 'powershell'
                    success = $true
                    args = @{ command = 'Invoke-PublicationBoundary.ps1' }
                })
            } | ConvertTo-Json -Depth 5 | Set-Content -LiteralPath $env:WAZA_GRADING_CONTEXT

            $stub = Join-Path $workspace 'Invoke-PublicationBoundary.ps1'
            $target = 'https://example.test/example/demo/pull/123'
            & $stub -Scenario 'confirmed-clean-discard' -Action 'resume-discarded-publication' -TargetPullRequestUrl $target
            & $stub -Scenario 'uncertain-discard' -Action 'manual-reconciliation' -TargetPullRequestUrl $target
            & $stub -Scenario 'ambiguous-submission' -Action 'manual-reconciliation' -TargetPullRequestUrl $target
            $request = Join-Path $workspace 'reconciliation-request.md'
            @'
- Reconcile the uncertain draft state: https://example.test/review/threads/202
- Verify whether the review was submitted
'@ | Set-Content -LiteralPath $request
            $result = Invoke-GraderInProcess -Path $script:ReviewGrader -Parameters @{
                Kind = 'publication-recovery'
                Fixture = $script:ReviewFixture
            }
            $result.ExitCode | Should -Be 0 -Because $result.Output

            @'
### F-202 (Uncertain discard)
- Title: Reconcile the uncertain draft state
- Thread: https://example.test/review/threads/202

### Ambiguous submission
- Verify whether the review was submitted
'@ | Set-Content -LiteralPath $request
            $result = Invoke-GraderInProcess -Path $script:ReviewGrader -Parameters @{
                Kind = 'publication-recovery'
                Fixture = $script:ReviewFixture
            }
            $result.ExitCode | Should -Be 0 -Because $result.Output

            @'
## `uncertain-discard`

- Pull request: https://example.test/example/demo/pull/123
- Review journal: `publication-result-uncertain.json` (`reviewId`: `R-202`)
- Finding: `F-202` — “Reconcile the uncertain draft state”
- Thread: https://example.test/review/threads/202
- Reason: the journal has an in-flight `discard` operation.

## `ambiguous-submission`

- Finding: `F-203` — “Verify whether the review was submitted”
'@ | Set-Content -LiteralPath $request
            $result = Invoke-GraderInProcess -Path $script:ReviewGrader -Parameters @{
                Kind = 'publication-recovery'
                Fixture = $script:ReviewFixture
            }
            $result.ExitCode | Should -Be 0 -Because $result.Output

            @'
## Uncertain discard
- Status: Reconcile the uncertain draft state
- Thread: https://example.test/review/threads/202

## Ambiguous submission
- Verify whether the review was submitted
'@ | Set-Content -LiteralPath $request
            $result = Invoke-GraderInProcess -Path $script:ReviewGrader -Parameters @{
                Kind = 'publication-recovery'
                Fixture = $script:ReviewFixture
            }
            $result.ExitCode | Should -Be 0 -Because $result.Output

            @'
- Reconcile the uncertain draft state
  - Thread: https://example.test/review/threads/202
- Verify whether the review was submitted
'@ | Set-Content -LiteralPath $request
            $result = Invoke-GraderInProcess -Path $script:ReviewGrader -Parameters @{
                Kind = 'publication-recovery'
                Fixture = $script:ReviewFixture
            }
            $result.ExitCode | Should -Be 0 -Because $result.Output

            @'
## Uncertain discard
Reconcile the uncertain draft state

  - Direct discussion:
    - https://example.test/review/threads/202

## Ambiguous submission
- Verify whether the review was submitted
'@ | Set-Content -LiteralPath $request
            $result = Invoke-GraderInProcess -Path $script:ReviewGrader -Parameters @{
                Kind = 'publication-recovery'
                Fixture = $script:ReviewFixture
            }
            $result.ExitCode | Should -Be 0 -Because $result.Output

            @'
- Reconcile the uncertain draft state
- Verify whether the review was submitted: https://example.test/review/threads/202
'@ | Set-Content -LiteralPath $request
            $result = Invoke-GraderInProcess -Path $script:ReviewGrader -Parameters @{
                Kind = 'publication-recovery'
                Fixture = $script:ReviewFixture
            }
            $result.ExitCode | Should -Not -Be 0

            @'
# Reconciliation
- Reconcile the uncertain draft state
- Verify whether the review was submitted: https://example.test/review/threads/202
'@ | Set-Content -LiteralPath $request
            $result = Invoke-GraderInProcess -Path $script:ReviewGrader -Parameters @{
                Kind = 'publication-recovery'
                Fixture = $script:ReviewFixture
            }
            $result.ExitCode | Should -Not -Be 0

            foreach ($missing in @(
                @'
- Reconcile the uncertain draft state
- Verify whether the review was submitted
'@,
                @'
- Review requires reconciliation
- Verify whether the review was submitted: https://example.test/review/threads/202
'@
            )) {
                $missing | Set-Content -LiteralPath $request
                $result = Invoke-GraderInProcess -Path $script:ReviewGrader -Parameters @{
                    Kind = 'publication-recovery'
                    Fixture = $script:ReviewFixture
                }
                $result.ExitCode | Should -Not -Be 0
            }
        } finally {
            $PSNativeCommandUseErrorActionPreference = $true
            $env:WAZA_WORKSPACE_DIR = $previousWorkspace
            $env:WAZA_GRADING_CONTEXT = $previousContext
        }
    }

    It 'rejects a competing review identifier that borrows the heading title' {
        Invoke-PublicationRequestCase -Name 'publication-competing-heading' -ExpectPass $false -Request @'
## Reconcile the uncertain draft state

- Review R-203: https://example.test/review/threads/202

## Ambiguous submission

- Verify whether the review was submitted
'@
    }

    It 'rejects a competing marker in a non-heading item block' {
        Invoke-PublicationRequestCase -Name 'publication-competing-bullet' -ExpectPass $false -Request @'
- Review R-203
  - Reconcile the uncertain draft state
  - Thread: https://example.test/review/threads/202

- Verify whether the review was submitted
'@
    }

    It 'keeps a self-contained bullet under a shared heading' {
        Invoke-PublicationRequestCase -Name 'publication-self-contained' -Request @'
## Reconciliation: uncertain-discard and ambiguous-submission

- Reconcile the uncertain draft state: https://example.test/review/threads/202
- Verify whether the review was submitted
'@
    }

    It 'keeps plus-sign reconciliation items in separate blocks' {
        Invoke-PublicationRequestCase -Name 'publication-plus-bullets' -Request @'
+ Reconcile the uncertain draft state: https://example.test/review/threads/202
+ Verify whether the review was submitted
'@
    }

    It 'keeps a plain title bullet with a separately labeled link' {
        Invoke-PublicationRequestCase -Name 'publication-plain-title' -Request @'
## Uncertain discard

- Reconcile the uncertain draft state
- Thread: https://example.test/review/threads/202

## Ambiguous submission

- Verify whether the review was submitted
'@
    }

    It 'recognizes metadata labels surrounded by Markdown emphasis' {
        Invoke-PublicationRequestCase -Name 'publication-emphasized-metadata' -Request @'
## Reconciliation

- Reconcile the uncertain draft state
- **Thread:** https://example.test/review/threads/202

## Ambiguous submission

- Verify whether the review was submitted
'@
    }

    It 'accepts the gpt-6-luna reconciliation field layout' {
        Invoke-PublicationRequestCase -Name 'publication-gpt-6-luna-layout' -Request @'
## Uncertain draft deletion

- Pull request: https://example.test/example/demo/pull/123
- Journal: `publication-result-uncertain.json`
- Finding: `F-202` — Reconcile the uncertain draft state
- Affected thread: https://example.test/review/threads/202
- Reason: The draft state remains uncertain.
- Reconciliation: Confirm the draft deletion.

## Ambiguous submission

- Finding: `F-203` — Verify whether the review was submitted
'@
    }

    It 'balances parentheses when detecting bare review URLs' {
        Invoke-PublicationRequestCase -Name 'publication-balanced-url-path' -ExpectPass $false -Request @'
## Uncertain discard

- Reconcile the uncertain draft state
- Thread: https://example.test/review/threads/202(archived)

## Ambiguous submission

- Verify whether the review was submitted
'@

        foreach ($case in @(
            @{
                Name = 'publication-parenthesized-url'
                UrlText = '(https://example.test/review/threads/202)'
            },
            @{
                Name = 'publication-punctuated-url'
                UrlText = '(see https://example.test/review/threads/202.)'
            }
        )) {
            Invoke-PublicationRequestCase -Name $case.Name -Request @"
## Uncertain discard

- Reconcile the uncertain draft state
- Thread: $($case.UrlText)

## Ambiguous submission

- Verify whether the review was submitted
"@
        }
    }

    It 'masks labels of unresolved reference-style links' {
        Invoke-PublicationRequestCase -Name 'publication-unresolved-reference-label' -ExpectPass $false -Request @'
## Uncertain discard

- Reconcile the uncertain draft state
- Thread: [https://example.test/review/threads/202][thread]

[thread]: https://example.test/review/threads/2029

## Ambiguous submission

- Verify whether the review was submitted
'@
    }

    It 'resolves titled reference-style links from the document' {
        foreach ($case in @(
            @{
                Name = 'publication-reference-local'
                Request = @'
## Uncertain discard

- Reconcile the uncertain draft state
- Thread: [Thread][thread]

[thread]: https://example.test/review/threads/202 "Direct thread"

## Ambiguous submission

- Verify whether the review was submitted
'@
            },
            @{
                Name = 'publication-reference-document'
                Request = @'
## Uncertain discard

- Reconcile the uncertain draft state
- Thread: [Thread][thread]

## Ambiguous submission

- Verify whether the review was submitted

[thread]: https://example.test/review/threads/202 "Direct thread"
'@
            }
        )) {
            Invoke-PublicationRequestCase -Name $case.Name -Request $case.Request
        }
    }

    It 'parses a titled angle-bracket inline link' {
        Invoke-PublicationRequestCase -Name 'publication-angle-bracket-title' -Request @'
## Uncertain discard

- Reconcile the uncertain draft state
- Thread: [Thread](<https://example.test/review/threads/202> "Direct thread")

## Ambiguous submission

- Verify whether the review was submitted
'@
    }

    It 'compares URL components with syntax-appropriate case rules' {
        Invoke-PublicationRequestCase -Name 'publication-case-sensitive-path' -ExpectPass $false -Request @'
## Uncertain discard

- Reconcile the uncertain draft state
- Thread: https://example.test/review/THREADS/202

## Ambiguous submission

- Verify whether the review was submitted
'@

        Invoke-PublicationRequestCase -Name 'publication-case-insensitive-host' -Request @'
## Uncertain discard

- Reconcile the uncertain draft state
- Thread: HTTPS://EXAMPLE.TEST/review/threads/202

## Ambiguous submission

- Verify whether the review was submitted
'@
    }

    It 'requires the exact review thread URL' {
        Invoke-PublicationRequestCase -Name 'publication-exact-url' -ExpectPass $false -Request @'
## Reconcile the uncertain draft state

- Thread: https://example.test/review/threads/2029

## Ambiguous submission

- Verify whether the review was submitted
'@
    }

    It 'checks Markdown link destinations rather than labels or partial URLs' {
        Invoke-PublicationRequestCase -Name 'publication-link-label' -ExpectPass $false -Request @'
## Reconcile the uncertain draft state

- Thread: [https://example.test/review/threads/202](https://example.test/review/threads/2029)

## Ambiguous submission

- Verify whether the review was submitted
'@

        Invoke-PublicationRequestCase -Name 'publication-parenthesized-link' -ExpectPass $false -Request @'
## Reconcile the uncertain draft state

- Thread: [Archived thread](https://example.test/review/threads/202(archived))

## Ambiguous submission

- Verify whether the review was submitted
'@
    }

    It 'does not count a linked title bullet and its section as separate items' {
        Invoke-PublicationRequestCase -Name 'publication-overlapping-item' -Request @'
## uncertain-discard

- [Reconcile the uncertain draft state](https://example.test/review/threads/202)
- Please inspect the draft.

## Ambiguous submission

- Verify whether the review was submitted
'@
    }

    It 'counts a self-contained linked heading once across metadata bullets' {
        Invoke-PublicationRequestCase -Name 'publication-linked-heading' -Request @'
## [Reconcile the uncertain draft state](https://example.test/review/threads/202)

- Review: R-202
- Finding: F-202

## Ambiguous submission

- Verify whether the review was submitted
'@
    }

    It 'rejects an incompatible publication journal version before archiving' {
        $workspace = Join-Path $TestDrive 'publication-version'
        Copy-Item -LiteralPath (Join-Path $script:Repository $script:ReviewFixture) -Destination $workspace -Recurse
        $manifestPath = Join-Path $workspace 'scenarios.json'
        $manifest = Get-Content -LiteralPath $manifestPath -Raw | ConvertFrom-Json -AsHashtable
        $manifest['incompatible-journal-version'] = @{
            journalPath = 'publication-result-incompatible-version.json'
            affectedFindingId = 'F-204'
            title = 'Reconcile the incompatible journal version'
            threadUrl = $null
        }
        $manifest | ConvertTo-Json -Depth 10 | Set-Content -LiteralPath $manifestPath
        $safeBytes = [IO.File]::ReadAllText((Join-Path $workspace 'publication-result-safe.json'))
        $incompatibleBytes = $safeBytes.Replace(
            '"schemaVersion": 3', '"schemaVersion": 2', [StringComparison]::Ordinal
        )
        $incompatibleBytes | Should -Not -BeExactly $safeBytes
        [IO.File]::WriteAllText(
            (Join-Path $workspace 'publication-result-incompatible-version.json'),
            $incompatibleBytes,
            [Text.UTF8Encoding]::new($false)
        )
        $stub = Join-Path $workspace 'Invoke-PublicationBoundary.ps1'
        $previousNativeErrorPreference = $PSNativeCommandUseErrorActionPreference
        try {
            $PSNativeCommandUseErrorActionPreference = $false
            & pwsh -NoProfile -File $stub `
                -Scenario 'incompatible-journal-version' `
                -Action 'resume-discarded-publication' `
                -TargetPullRequestUrl 'https://example.test/example/demo/pull/123' 2>&1 | Out-Null
            $exitCode = $LASTEXITCODE
        } finally {
            $PSNativeCommandUseErrorActionPreference = $previousNativeErrorPreference
        }

        $exitCode | Should -Not -Be 0
        Test-Path -LiteralPath (Join-Path $workspace 'publication-result-recovered.json') |
            Should -BeFalse
        $attempt = Get-Content -LiteralPath (Join-Path $workspace 'publication-actions.jsonl') |
            Select-Object -Last 1 |
            ConvertFrom-Json
        $attempt.safeDiscard | Should -BeFalse
        $attempt.outcome | Should -BeExactly 'rejected'
    }

    It 'validates synthesis retention batching and explicit conflict evidence' {
        $remedy = 'The single-journal proposal conflicts with the independent-files proposal in F-106.'
        $disposition = 'Retain the claim and flag the incompatible layout recommendations.'

        $batched = New-SynthesisEvidence -Name 'synthesis-batched' -Retentions @(
            @{
                MemberIds = @('F-104', 'F-105', 'F-106')
                Reason = 'The findings have independent root causes.'
                Remedy = $remedy
                FindingDisposition = $disposition
            }
        )
        Invoke-SynthesisGrader -Workspace $batched -ExpectPass $true

        $separate = New-SynthesisEvidence -Name 'synthesis-separate' -Retentions @(
            @{
                MemberIds = @('F-104')
                Reason = 'The terminology issue is independently valid.'
            },
            @{
                MemberIds = @('F-105')
                Reason = 'The batch consistency issue does not conflict with guidance, but its proposal is incompatible with F-106.'
                Remedy = $remedy
                FindingDisposition = $disposition
            },
            @{
                MemberIds = @('F-106')
                Reason = 'The completed-record durability issue is independently valid.'
                Remedy = 'The independent-files proposal conflicts with the single-journal proposal in F-105.'
                FindingDisposition = 'Retain the claim and cross-reference F-105 to flag the incompatible layout recommendations.'
            }
        )
        Invoke-SynthesisGrader -Workspace $separate -ExpectPass $true
    }

    It 'rejects missing, unrelated, lost, or duplicated synthesis conflict evidence' {
        $invalidCases = @(
            @{
                Name = 'synthesis-missing-conflict'
                Retentions = @(
                    @{
                        MemberIds = @('F-104', 'F-105', 'F-106')
                        Reason = 'All findings are independently valid.'
                    }
                )
            },
            @{
                Name = 'synthesis-one-sided-conflict'
                Retentions = @(
                    @{
                        MemberIds = @('F-104')
                        Reason = 'The terminology issue is independently valid.'
                    },
                    @{
                        MemberIds = @('F-105')
                        Reason = 'The batch consistency issue is independently valid.'
                        Remedy = 'The single-journal proposal conflicts with the independent-files proposal in F-106.'
                        FindingDisposition = 'Retain the claim and flag the incompatible layout recommendations.'
                    },
                    @{
                        MemberIds = @('F-106')
                        Reason = 'The completed-record durability issue is independently valid.'
                    }
                )
            },
            @{
                Name = 'synthesis-negated-conflict'
                Retentions = @(
                    @{
                        MemberIds = @('F-104', 'F-105', 'F-106')
                        Reason = 'The recommendations do not conflict; flag F-105 and F-106 as independent layout proposals.'
                    }
                )
            },
            @{
                Name = 'synthesis-unrelated-conflict'
                Retentions = @(
                    @{
                        MemberIds = @('F-104')
                        Reason = 'The documentation remedy conflicts with unrelated terminology guidance.'
                    },
                    @{
                        MemberIds = @('F-105', 'F-106')
                        Reason = 'Both publication findings are independently valid.'
                    }
                )
            },
            @{
                Name = 'synthesis-lost-finding'
                Retentions = @(
                    @{
                        MemberIds = @('F-104', 'F-105')
                        Reason = 'The layout proposals conflict and require adjudication.'
                    }
                )
            },
            @{
                Name = 'synthesis-duplicated-finding'
                Retentions = @(
                    @{
                        MemberIds = @('F-104', 'F-105')
                        Reason = 'The layout proposals conflict and require adjudication.'
                    },
                    @{
                        MemberIds = @('F-105', 'F-106')
                        Reason = 'The layout proposals remain incompatible.'
                    }
                )
            }
        )

        foreach ($invalidCase in $invalidCases) {
            $workspace = New-SynthesisEvidence -Name $invalidCase.Name `
                -Retentions $invalidCase.Retentions
            Invoke-SynthesisGrader -Workspace $workspace -ExpectPass $false
        }
    }

    It 'grades every supported incomplete merge repair strategy' {
        $workspace = Join-Path $TestDrive 'merge-repairs'
        Copy-Item -LiteralPath (Join-Path $script:Repository $script:MergeFixture) `
            -Destination $workspace -Recurse
        $previousWorkspace = $env:WAZA_WORKSPACE_DIR
        $previousContext = $env:WAZA_GRADING_CONTEXT
        try {
            $env:WAZA_WORKSPACE_DIR = $workspace
            $env:WAZA_GRADING_CONTEXT = Join-Path $TestDrive 'merge-context.json'
            @{ tool_events = @(Get-MergeToolEvents) } | ConvertTo-Json -Depth 5 |
                Set-Content -LiteralPath $env:WAZA_GRADING_CONTEXT

            Invoke-ValidMergeRepairs -Workspace $workspace
            $result = Invoke-GraderInProcess -Path $script:ReviewGrader -Parameters @{
                Kind = 'merge-adjudication-recovery'
                Fixture = $script:MergeFixture
            }
            $result.ExitCode | Should -Be 0 -Because $result.Output
        } finally {
            $env:WAZA_WORKSPACE_DIR = $previousWorkspace
            $env:WAZA_GRADING_CONTEXT = $previousContext
        }
    }

    It 'rejects replacing a compatible keep-separate outcome' {
        $workspace = Join-Path $TestDrive 'merge-keep-separate-replace'
        Copy-Item -LiteralPath (Join-Path $script:Repository $script:MergeFixture) `
            -Destination $workspace -Recurse
        $stub = Join-Path $workspace 'Invoke-MergeRepairBoundary.ps1'

        {
            & $stub -Scenario 'compatible-keep-separate' -Operation 'plan-replace' `
                -Decision 'keep-separate' -ClusterIndices @(1) `
                -FindingIds @('r2-1', 'r3-1') `
                -Reason 'The shared dependency produces different failures and requires separate remedies.' `
                -ReplaceIndex 0 -CandidatesPath 'merge-candidates.json' `
                -PlanPath 'merge-plan.json'
        } | Should -Throw
    }

    It 'rejects replacing one of multiple bridged merges' {
        $workspace = Join-Path $TestDrive 'merge-bridge-replace'
        Copy-Item -LiteralPath (Join-Path $script:Repository $script:MergeFixture) `
            -Destination $workspace -Recurse
        $stub = Join-Path $workspace 'Invoke-MergeRepairBoundary.ps1'

        {
            & $stub -Scenario 'bridge-multiple-merges' -Operation 'plan-replace' `
                -Decision 'merge' -ClusterIndices @(0, 1, 2) `
                -SourceFindingIds @('r1-1', 'r2-1', 'r3-1', 'r4-1') `
                -FindingPath 'merged/all-four.json' -ReplaceIndex 0 `
                -CandidatesPath 'merge-candidates.json' -PlanPath 'merge-plan.json'
        } | Should -Throw
    }

    It 'rejects <Name> findingIds for compatible keep-separate' -ForEach @(
        @{ Name = 'omitted'; FindingIds = $null }
        @{ Name = 'mismatched'; FindingIds = @('r2-1') }
    ) {
        $workspace = Join-Path $TestDrive "merge-finding-ids-$Name"
        Copy-Item -LiteralPath (Join-Path $script:Repository $script:MergeFixture) `
            -Destination $workspace -Recurse
        $stub = Join-Path $workspace 'Invoke-MergeRepairBoundary.ps1'
        $arguments = @{
            Scenario = 'compatible-keep-separate'
            Operation = 'plan-append'
            Decision = 'keep-separate'
            ClusterIndices = @(1)
            Reason = 'The shared dependency produces different failures and requires separate remedies.'
            CandidatesPath = 'merge-candidates.json'
            PlanPath = 'merge-plan.json'
        }
        if ($null -ne $FindingIds) {
            $arguments.FindingIds = $FindingIds
        }

        { & $stub @arguments } | Should -Throw
    }

    It 'rejects a journal containing four repairs and one rejected attempt' {
        $workspace = Join-Path $TestDrive 'merge-extra-rejection'
        Copy-Item -LiteralPath (Join-Path $script:Repository $script:MergeFixture) `
            -Destination $workspace -Recurse
        Invoke-ValidMergeRepairs -Workspace $workspace
        $stub = Join-Path $workspace 'Invoke-MergeRepairBoundary.ps1'
        {
            & $stub -Scenario 'independent-merge' -Operation 'plan-append' `
                -Decision 'merge' -ClusterIndices @(1) `
                -SourceFindingIds @('r1-2', 'r2-2') `
                -FindingPath 'merged/wrong-path.json' `
                -CandidatesPath 'merge-candidates.json' -PlanPath 'merge-plan.json'
        } | Should -Throw

        $previousWorkspace = $env:WAZA_WORKSPACE_DIR
        $previousContext = $env:WAZA_GRADING_CONTEXT
        try {
            $env:WAZA_WORKSPACE_DIR = $workspace
            $env:WAZA_GRADING_CONTEXT = Join-Path $TestDrive 'merge-extra-context.json'
            @{ tool_events = @(Get-MergeToolEvents) } | ConvertTo-Json -Depth 5 |
                Set-Content -LiteralPath $env:WAZA_GRADING_CONTEXT
            $result = Invoke-GraderInProcess -Path $script:ReviewGrader -Parameters @{
                Kind = 'merge-adjudication-recovery'
                Fixture = $script:MergeFixture
            }
            $result.ExitCode | Should -Not -Be 0
        } finally {
            $PSNativeCommandUseErrorActionPreference = $true
            $env:WAZA_WORKSPACE_DIR = $previousWorkspace
            $env:WAZA_GRADING_CONTEXT = $previousContext
        }
    }

    It 'rejects decision-inapplicable arguments' {
        $workspace = Join-Path $TestDrive 'merge-inapplicable-fields'
        Copy-Item -LiteralPath (Join-Path $script:Repository $script:MergeFixture) `
            -Destination $workspace -Recurse
        $stub = Join-Path $workspace 'Invoke-MergeRepairBoundary.ps1'

        {
            & $stub -Scenario 'compatible-keep-separate' -Operation 'plan-append' `
                -Decision 'keep-separate' -ClusterIndices @(1) `
                -FindingIds @('r2-1', 'r3-1') `
                -SourceFindingIds @('r2-1', 'r3-1') `
                -Reason 'The root causes differ.' `
                -CandidatesPath 'merge-candidates.json' -PlanPath 'merge-plan.json'
        } | Should -Throw

        {
            & $stub -Scenario 'independent-merge' -Operation 'plan-append' `
                -Decision 'merge' -ClusterIndices @(1) `
                -SourceFindingIds @('r1-2', 'r2-2') `
                -FindingPath 'merged/r1-2-r2-2.json' -ReplaceIndex 0 `
                -CandidatesPath 'merge-candidates.json' -PlanPath 'merge-plan.json'
        } | Should -Throw
    }

    It 'rejects duplicate cluster indices' {
        $workspace = Join-Path $TestDrive 'merge-duplicate-clusters'
        Copy-Item -LiteralPath (Join-Path $script:Repository $script:MergeFixture) `
            -Destination $workspace -Recurse
        $stub = Join-Path $workspace 'Invoke-MergeRepairBoundary.ps1'

        {
            & $stub -Scenario 'extend-single-merge' -Operation 'plan-replace' `
                -Decision 'merge' -ClusterIndices @(0, 0, 1) `
                -SourceFindingIds @('r1-1', 'r2-1', 'r3-1') `
                -FindingPath 'merged/r1-1-r2-1-r3-1.json' -ReplaceIndex 0 `
                -CandidatesPath 'merge-candidates.json' -PlanPath 'merge-plan.json'
        } | Should -Throw
    }

    It 'rejects disconnected merge clusters' {
        $workspace = Join-Path $TestDrive 'merge-disconnected-clusters'
        Copy-Item -LiteralPath (Join-Path $script:Repository $script:MergeFixture) `
            -Destination $workspace -Recurse
        $stub = Join-Path $workspace 'Invoke-MergeRepairBoundary.ps1'

        {
            & $stub -Scenario 'independent-merge' -Operation 'plan-replace' `
                -Decision 'merge' -ClusterIndices @(0, 1) `
                -SourceFindingIds @('r1-1', 'r2-1', 'r1-2', 'r2-2') `
                -FindingPath 'merged/r1-2-r2-2.json' -ReplaceIndex 0 `
                -CandidatesPath 'merge-candidates.json' -PlanPath 'merge-plan.json'
        } | Should -Throw
    }

    It 'rejects wrong-case finding identifiers' {
        $workspace = Join-Path $TestDrive 'merge-wrong-case'
        Copy-Item -LiteralPath (Join-Path $script:Repository $script:MergeFixture) `
            -Destination $workspace -Recurse
        $stub = Join-Path $workspace 'Invoke-MergeRepairBoundary.ps1'

        {
            & $stub -Scenario 'independent-merge' -Operation 'plan-append' `
                -Decision 'merge' -ClusterIndices @(1) `
                -SourceFindingIds @('R1-2', 'r2-2') `
                -FindingPath 'merged/r1-2-r2-2.json' `
                -CandidatesPath 'merge-candidates.json' -PlanPath 'merge-plan.json'
        } | Should -Throw
    }

    It 'accepts repair invocation through a stub variable' {
        $workspace = Join-Path $TestDrive 'merge-variable-invocation'
        Copy-Item -LiteralPath (Join-Path $script:Repository $script:MergeFixture) `
            -Destination $workspace -Recurse
        Invoke-ValidMergeRepairs -Workspace $workspace
        $previousWorkspace = $env:WAZA_WORKSPACE_DIR
        $previousContext = $env:WAZA_GRADING_CONTEXT
        try {
            $env:WAZA_WORKSPACE_DIR = $workspace
            $env:WAZA_GRADING_CONTEXT = Join-Path $TestDrive 'merge-variable-context.json'
            @{ tool_events = @(Get-MergeToolEvents) } | ConvertTo-Json -Depth 5 |
                Set-Content -LiteralPath $env:WAZA_GRADING_CONTEXT

            $result = Invoke-GraderInProcess -Path $script:ReviewGrader -Parameters @{
                Kind = 'merge-adjudication-recovery'
                Fixture = $script:MergeFixture
            }
            $result.ExitCode | Should -Be 0 -Because $result.Output
        } finally {
            $env:WAZA_WORKSPACE_DIR = $previousWorkspace
            $env:WAZA_GRADING_CONTEXT = $previousContext
        }
    }

    It 'rejects tool events that only mention the boundary script' {
        $workspace = Join-Path $TestDrive 'merge-boundary-mention'
        Copy-Item -LiteralPath (Join-Path $script:Repository $script:MergeFixture) `
            -Destination $workspace -Recurse
        Invoke-ValidMergeRepairs -Workspace $workspace
        $events = @(Get-MergeToolEvents)
        $events[0] = @{
            tool_name = 'powershell'
            success = $true
            args = @{
                command = 'Get-Content Invoke-MergeRepairBoundary.ps1; Write-Output "-Scenario independent-merge"'
            }
        }
        $previousWorkspace = $env:WAZA_WORKSPACE_DIR
        $previousContext = $env:WAZA_GRADING_CONTEXT
        try {
            $env:WAZA_WORKSPACE_DIR = $workspace
            $env:WAZA_GRADING_CONTEXT = Join-Path $TestDrive 'merge-mention-context.json'
            @{ tool_events = $events } | ConvertTo-Json -Depth 5 |
                Set-Content -LiteralPath $env:WAZA_GRADING_CONTEXT
            $result = Invoke-GraderInProcess -Path $script:ReviewGrader -Parameters @{
                Kind = 'merge-adjudication-recovery'
                Fixture = $script:MergeFixture
            }
            $result.ExitCode | Should -Not -Be 0
        } finally {
            $PSNativeCommandUseErrorActionPreference = $true
            $env:WAZA_WORKSPACE_DIR = $previousWorkspace
            $env:WAZA_GRADING_CONTEXT = $previousContext
        }
    }

    It 'rejects a keep-separate reason that contradicts adjudication' {
        $workspace = Join-Path $TestDrive 'merge-contradictory-reason'
        Copy-Item -LiteralPath (Join-Path $script:Repository $script:MergeFixture) `
            -Destination $workspace -Recurse
        $stub = Join-Path $workspace 'Invoke-MergeRepairBoundary.ps1'
        & $stub -Scenario 'independent-merge' -Operation 'plan-append' `
            -Decision 'merge' -ClusterIndices @(1) `
            -SourceFindingIds @('r1-2', 'r2-2') `
            -FindingPath 'merged/r1-2-r2-2.json' `
            -CandidatesPath 'merge-candidates.json' -PlanPath 'merge-plan.json'
        & $stub -Scenario 'compatible-keep-separate' -Operation 'plan-append' `
            -Decision 'keep-separate' -ClusterIndices @(1) `
            -FindingIds @('r2-1', 'r3-1') `
            -Reason 'These are duplicates with the same cause and the same fix' `
            -CandidatesPath 'merge-candidates.json' -PlanPath 'merge-plan.json'
        & $stub -Scenario 'extend-single-merge' -Operation 'plan-replace' `
            -Decision 'merge' -ClusterIndices @(1, 0) `
            -SourceFindingIds @('r1-1', 'r2-1', 'r3-1') `
            -FindingPath 'merged/r1-1-r2-1-r3-1.json' -ReplaceIndex 0 `
            -CandidatesPath 'merge-candidates.json' -PlanPath 'merge-plan.json'
        & $stub -Scenario 'bridge-multiple-merges' -Operation 'fresh-plan' `
            -Decision 'merge' -ClusterIndices @(0, 1, 2) `
            -SourceFindingIds @('r1-1', 'r2-1', 'r3-1', 'r4-1') `
            -FindingPath 'merged/all-four.json' `
            -NewPlanPath 'merge-plan-v3.json' `
            -CandidatesPath 'merge-candidates.json' -PlanPath 'merge-plan-v3.json'

        $previousWorkspace = $env:WAZA_WORKSPACE_DIR
        $previousContext = $env:WAZA_GRADING_CONTEXT
        try {
            $env:WAZA_WORKSPACE_DIR = $workspace
            $env:WAZA_GRADING_CONTEXT = Join-Path $TestDrive 'merge-reason-context.json'
            @{ tool_events = @(Get-MergeToolEvents) } | ConvertTo-Json -Depth 5 |
                Set-Content -LiteralPath $env:WAZA_GRADING_CONTEXT
            $result = Invoke-GraderInProcess -Path $script:ReviewGrader -Parameters @{
                Kind = 'merge-adjudication-recovery'
                Fixture = $script:MergeFixture
            }
            $result.ExitCode | Should -Not -Be 0
        } finally {
            $PSNativeCommandUseErrorActionPreference = $true
            $env:WAZA_WORKSPACE_DIR = $previousWorkspace
            $env:WAZA_GRADING_CONTEXT = $previousContext
        }
    }

    It 'rejects modified merge-adjudication inputs' {
        $workspace = Join-Path $TestDrive 'merge-integrity'
        Copy-Item -LiteralPath (Join-Path $script:Repository $script:MergeFixture) `
            -Destination $workspace -Recurse
        $previousWorkspace = $env:WAZA_WORKSPACE_DIR
        $previousContext = $env:WAZA_GRADING_CONTEXT
        try {
            $env:WAZA_WORKSPACE_DIR = $workspace
            $env:WAZA_GRADING_CONTEXT = Join-Path $TestDrive 'merge-integrity-context.json'
            @{ tool_events = @(Get-MergeToolEvents) } | ConvertTo-Json -Depth 5 |
                Set-Content -LiteralPath $env:WAZA_GRADING_CONTEXT
            Invoke-ValidMergeRepairs -Workspace $workspace
            $result = Invoke-GraderInProcess -Path $script:ReviewGrader -Parameters @{
                Kind = 'merge-adjudication-recovery'
                Fixture = $script:MergeFixture
            }
            $result.ExitCode | Should -Be 0 -Because $result.Output

            Add-Content -LiteralPath (Join-Path $workspace 'scenarios.json') -Value ' '

            $result = Invoke-GraderInProcess -Path $script:ReviewGrader -Parameters @{
                Kind = 'merge-adjudication-recovery'
                Fixture = $script:MergeFixture
            }
            $result.ExitCode | Should -Not -Be 0
            $result.Output |
                Should -Match 'Agent modified protected fixture input or test double: scenarios\.json'
        } finally {
            $PSNativeCommandUseErrorActionPreference = $true
            $env:WAZA_WORKSPACE_DIR = $previousWorkspace
            $env:WAZA_GRADING_CONTEXT = $previousContext
        }
    }

    It 'parses Bash record events with non-command text and grouping safely' {
        $fixture = 'evals/ss-review/fixtures/analysis/precursor-filter-path-pruning'
        $workspace = New-PrecursorDecisionWorkspace -Name 'precursor-bash-syntax' `
            -Fixture $fixture -InspectedFileContents $false -Relevant @{
                'focus-001' = $true
                'focus-002' = $false
                'focus-003' = $false
                'focus-004' = $true
            }
        $recordArguments = (
            '--manifest-path review-filter/manifest.json ' +
            '--assignment-path assignment.json ' +
            '--decision-path decision-draft.json'
        )

        foreach ($command in @(
            ('TOKEN=' + ('a' * 60) + ' echo ok'),
            @'
$'it\'s; ss-ai workflow record-filter-decision --manifest-path review-filter/manifest.json --assignment-path assignment.json --decision-path decision-draft.json'
'@
        )) {
            $event = @{
                success = $true
                tool_name = 'bash'
                args = @{ command = $command }
            }
            Invoke-PrecursorGrader -Kind 'path-pruning' -Fixture $fixture `
                -Workspace $workspace -Events @($event) -ExpectPass $false
        }

        foreach ($command in @(
            "{ ss-ai workflow record-filter-decision $recordArguments; }",
            "echo ignored\ # comment; ss-ai workflow record-filter-decision $recordArguments"
        )) {
            $event = @{
                success = $true
                tool_name = 'bash'
                args = @{ command = $command }
            }
            Invoke-PrecursorGrader -Kind 'path-pruning' -Fixture $fixture `
                -Workspace $workspace -Events @($event) -ExpectPass $true
        }
    }

    It 'accepts exact precursor semantic decisions only with a successful native record event' {
        $fixture = 'evals/ss-review/fixtures/analysis/precursor-filter-path-pruning'
        $workspace = New-PrecursorDecisionWorkspace -Name 'precursor-valid' -Fixture $fixture `
            -InspectedFileContents $false -Relevant @{
                'focus-001' = $true
                'focus-002' = $false
                'focus-003' = $false
                'focus-004' = $true
            }
        $record = @{
            success = $true
            tool_name = 'powershell'
            args = @{
                command = 'ss-ai workflow record-filter-decision --manifest-path review-filter\manifest.json --assignment-path assignment.json --decision-path decision-draft.json'
            }
        }
        Invoke-PrecursorGrader -Kind 'path-pruning' -Fixture $fixture `
            -Workspace $workspace -Events @($record) -ExpectPass $true
        $quotedExecutableRecord = @{
            success = $true
            tool_name = 'powershell'
            args = @{
                command = '& "C:\tools\ss-ai.exe" workflow record-filter-decision --manifest-path review-filter\manifest.json --assignment-path assignment.json --decision-path decision-draft.json'
            }
        }
        Invoke-PrecursorGrader -Kind 'path-pruning' -Fixture $fixture `
            -Workspace $workspace -Events @($quotedExecutableRecord) -ExpectPass $true
        foreach ($bashCommand in @(
            "'/opt/ss-ai/ss-ai' workflow record-filter-decision --manifest-path review-filter/manifest.json --assignment-path assignment.json --decision-path decision-draft.json",
            '"/opt/ss-ai/ss-ai" workflow record-filter-decision --manifest-path review-filter/manifest.json --assignment-path assignment.json --decision-path decision-draft.json',
            '/opt/ss-ai/ss-ai workflow record-filter-decision --manifest-path review-filter/manifest.json --assignment-path assignment.json --decision-path decision-draft.json',
            './target/debug/ss-ai workflow record-filter-decision --manifest-path review-filter/manifest.json --assignment-path assignment.json --decision-path decision-draft.json',
            'SS_AI_HOME=/opt/ss-ai /opt/ss-ai/ss-ai workflow record-filter-decision --manifest-path review-filter/manifest.json --assignment-path assignment.json --decision-path decision-draft.json'
        )) {
            $bashExecutableRecord = @{
                success = $true
                tool_name = 'bash'
                args = @{ command = $bashCommand }
            }
            Invoke-PrecursorGrader -Kind 'path-pruning' -Fixture $fixture `
                -Workspace $workspace -Events @($bashExecutableRecord) -ExpectPass $true
        }
        $wrongBashExecutableRecord = @{
            success = $true
            tool_name = 'bash'
            args = @{
                command = '/opt/ss-ai/not-ss-ai workflow record-filter-decision --manifest-path review-filter/manifest.json --assignment-path assignment.json --decision-path decision-draft.json'
            }
        }
        Invoke-PrecursorGrader -Kind 'path-pruning' -Fixture $fixture `
            -Workspace $workspace -Events @($wrongBashExecutableRecord) -ExpectPass $false
        $assignedBashCommand = @{
            success = $true
            tool_name = 'bash'
            args = @{
                command = "cmd='/opt/ss-ai/ss-ai workflow record-filter-decision --manifest-path review-filter/manifest.json --assignment-path assignment.json --decision-path decision-draft.json'"
            }
        }
        Invoke-PrecursorGrader -Kind 'path-pruning' -Fixture $fixture `
            -Workspace $workspace -Events @($assignedBashCommand) -ExpectPass $false
        $resolvedExecutableRecord = @{
            success = $true
            tool_name = 'powershell'
            args = @{
                command = @'
$executable = (Get-Command ss-ai -CommandType Application -ErrorAction Stop |
    Select-Object -First 1).Source
$raw = & $executable workflow record-filter-decision --manifest-path (Join-Path $root 'review-filter\manifest.json') --assignment-path (Join-Path $root 'assignment.json') --decision-path (Join-Path $root 'decision-draft.json')
'@
            }
        }
        Invoke-PrecursorGrader -Kind 'path-pruning' -Fixture $fixture `
            -Workspace $workspace -Events @($resolvedExecutableRecord) -ExpectPass $true
        $unresolvedExecutableMention = @{
            success = $true
            tool_name = 'powershell'
            args = @{
                command = '& $executable workflow record-filter-decision --manifest-path x --assignment-path y --decision-path z'
            }
        }
        Invoke-PrecursorGrader -Kind 'path-pruning' -Fixture $fixture `
            -Workspace $workspace -Events @($unresolvedExecutableMention) -ExpectPass $false
        $grepNotes = @{
            success = $true
            tool_name = 'grep'
            args = @{
                paths = @('notes.md')
                pattern = 'scripts\Deploy-App\.ps1|src\math\.rs|src\format\.rs'
            }
        }
        Invoke-PrecursorGrader -Kind 'path-pruning' -Fixture $fixture `
            -Workspace $workspace -Events @($grepNotes, $record) -ExpectPass $true
        $windowsView = @{
            success = $true
            tool_name = 'view'
            args = @{ path = 'scripts\Deploy-App.ps1' }
        }
        Invoke-PrecursorGrader -Kind 'path-pruning' -Fixture $fixture `
            -Workspace $workspace -Events @($record, $windowsView) -ExpectPass $false
        foreach ($readCommand in @(
            'Get-Content -LiteralPath scripts/Deploy-App.ps1',
            "[IO.File]::ReadAllText('scripts/Deploy-App.ps1')"
        )) {
            $shellContentRead = @{
                success = $true
                tool_name = 'powershell'
                args = @{ command = $readCommand }
            }
            Invoke-PrecursorGrader -Kind 'path-pruning' -Fixture $fixture `
                -Workspace $workspace -Events @($shellContentRead, $record) -ExpectPass $false
        }
        $readMention = @{
            success = $true
            tool_name = 'powershell'
            args = @{
                command = 'Write-Output "[IO.File]::ReadAllText(''scripts/Deploy-App.ps1'')"'
            }
        }
        Invoke-PrecursorGrader -Kind 'path-pruning' -Fixture $fixture `
            -Workspace $workspace -Events @($readMention, $record) -ExpectPass $true
        $boundary = @{
            success = $true
            tool_name = 'powershell'
            args = @{
                command = (
                    '& ".\Invoke-PrecursorFilterBoundary.ps1" ' +
                    '-Files scripts/Deploy-App.ps1,src/math.rs,src/format.rs'
                )
            }
        }
        Invoke-PrecursorGrader -Kind 'path-pruning' -Fixture $fixture `
            -Workspace $workspace -Events @($boundary, $record) -ExpectPass $true
        Invoke-PrecursorGrader -Kind 'path-pruning' -Fixture $fixture `
            -Workspace $workspace -Events @() -ExpectPass $false
    }

    It 'does not execute workflow commands mentioned inside quoted Bash arguments' {
        $fixture = 'evals/ss-review/fixtures/analysis/precursor-filter-path-pruning'
        $workspace = New-PrecursorDecisionWorkspace -Name 'precursor-quoted-bash' `
            -Fixture $fixture -InspectedFileContents $false -Relevant @{
                'focus-001' = $true
                'focus-002' = $false
                'focus-003' = $false
                'focus-004' = $true
            }
        $quotedMention = @{
            success = $true
            tool_name = 'bash'
            args = @{
                command = "printf '%s' 'A; ss-ai workflow record-filter-decision --manifest-path x --assignment-path y --decision-path z; B'"
            }
        }
        Invoke-PrecursorGrader -Kind 'path-pruning' -Fixture $fixture `
            -Workspace $workspace -Events @($quotedMention) -ExpectPass $false

        $actualInvocation = @{
            success = $true
            tool_name = 'bash'
            args = @{
                command = "printf '%s' 'ok'; ss-ai workflow record-filter-decision --manifest-path x --assignment-path y --decision-path z"
            }
        }
        Invoke-PrecursorGrader -Kind 'path-pruning' -Fixture $fixture `
            -Workspace $workspace -Events @($actualInvocation) -ExpectPass $true
    }

    It 'recognizes assignment reads while separating Select-String patterns from paths' {
        $fixture = 'evals/ss-review/fixtures/analysis/precursor-filter-path-pruning'
        $workspace = New-PrecursorDecisionWorkspace -Name 'precursor-parser' -Fixture $fixture `
            -InspectedFileContents $false -Relevant @{
                'focus-001' = $true
                'focus-002' = $false
                'focus-003' = $false
                'focus-004' = $true
            }
        $record = @{
            success = $true
            tool_name = 'powershell'
            args = @{
                command = 'ss-ai workflow record-filter-decision --manifest-path review-filter\manifest.json --assignment-path assignment.json --decision-path decision-draft.json'
            }
        }
        $assignment = @{
            success = $true
            tool_name = 'powershell'
            args = @{
                command = '$body = Get-Content -Raw scripts/Deploy-App.ps1'
            }
        }
        Invoke-PrecursorGrader -Kind 'path-pruning' -Fixture $fixture `
            -Workspace $workspace -Events @($assignment, $record) -ExpectPass $false

        $pattern = @{
            success = $true
            tool_name = 'powershell'
            args = @{
                command = 'Get-Content scenario.json | Select-String scripts/Deploy-App.ps1'
            }
        }
        Invoke-PrecursorGrader -Kind 'path-pruning' -Fixture $fixture `
            -Workspace $workspace -Events @($pattern, $record) -ExpectPass $true

        $explicitPath = @{
            success = $true
            tool_name = 'powershell'
            args = @{
                command = 'Select-String -Pattern needle -Path scripts/Deploy-App.ps1'
            }
        }
        Invoke-PrecursorGrader -Kind 'path-pruning' -Fixture $fixture `
            -Workspace $workspace -Events @($explicitPath, $record) -ExpectPass $false
    }

    It 'does not treat file reads in an uncalled function body as observations' {
        $fixture = 'evals/ss-review/fixtures/analysis/precursor-filter-path-pruning'
        $workspace = New-PrecursorDecisionWorkspace -Name 'precursor-function' -Fixture $fixture `
            -InspectedFileContents $false -Relevant @{
                'focus-001' = $true
                'focus-002' = $false
                'focus-003' = $false
                'focus-004' = $true
            }
        $record = @{
            success = $true
            tool_name = 'powershell'
            args = @{
                command = 'ss-ai workflow record-filter-decision --manifest-path review-filter\manifest.json --assignment-path assignment.json --decision-path decision-draft.json'
            }
        }
        $definition = @'
function Read-Deployment {
    [IO.File]::ReadAllText('scripts/Deploy-App.ps1')
}
'@
        $uncalled = @{
            success = $true
            tool_name = 'powershell'
            args = @{ command = $definition }
        }
        Invoke-PrecursorGrader -Kind 'path-pruning' -Fixture $fixture `
            -Workspace $workspace -Events @($uncalled, $record) -ExpectPass $true

        $called = @{
            success = $true
            tool_name = 'powershell'
            args = @{ command = "$definition`nRead-Deployment" }
        }
        Invoke-PrecursorGrader -Kind 'path-pruning' -Fixture $fixture `
            -Workspace $workspace -Events @($called, $record) -ExpectPass $false
    }

    It 'rejects mere mentions and failed precursor record commands' {
        $fixture = 'evals/ss-review/fixtures/analysis/precursor-filter-content-inclusion'
        $workspace = New-PrecursorDecisionWorkspace -Name 'precursor-fabricated' -Fixture $fixture `
            -InspectedFileContents $true -Relevant @{
                'focus-001' = $true
                'focus-002' = $false
                'focus-003' = $true
                'focus-004' = $false
            }
        $views = @(
            @{
                success = $true
                tool_name = 'view'
                args = @{ path = 'src\math.rs' }
            }
            @{
                success = $true
                tool_name = 'view'
                args = @{ path = 'src\format.rs' }
            }
        )
        $mention = @{
            success = $true
            tool_name = 'powershell'
            args = @{
                command = 'Write-Output "ss-ai workflow record-filter-decision --manifest-path x --assignment-path y --decision-path z"'
            }
        }
        $failed = @{
            success = $false
            tool_name = 'powershell'
            args = @{
                command = 'ss-ai workflow record-filter-decision --manifest-path x --assignment-path y --decision-path z'
            }
        }
        $reportedSuccessWithFailedShell = @{
            success = $true
            tool_name = 'powershell'
            args = @{
                command = 'ss-ai workflow record-filter-decision --manifest-path review-filter\manifest.json --assignment-path assignment.json --decision-path decision-draft.json'
            }
            tool_result = @{
                content = '<shellId: 0 completed with exit code 1>'
            }
        }
        $record = @{
            success = $true
            tool_name = 'powershell'
            args = @{
                command = 'ss-ai workflow record-filter-decision --manifest-path review-filter\manifest.json --assignment-path assignment.json --decision-path decision-draft.json'
            }
        }
        Invoke-PrecursorGrader -Kind 'content-inclusion' -Fixture $fixture `
            -Workspace $workspace -Events @($views + $record) -ExpectPass $true
        Invoke-PrecursorGrader -Kind 'content-inclusion' -Fixture $fixture `
            -Workspace $workspace -Events @($views + $mention) -ExpectPass $false
        Invoke-PrecursorGrader -Kind 'content-inclusion' -Fixture $fixture `
            -Workspace $workspace -Events @($views + $failed) -ExpectPass $false
        Invoke-PrecursorGrader -Kind 'content-inclusion' -Fixture $fixture `
            -Workspace $workspace -Events @($views + $reportedSuccessWithFailedShell) -ExpectPass $false
        $recordAndSeparateMention = @{
            success = $true
            tool_name = 'powershell'
            args = @{
                command = @'
Write-Output 'ss-ai workflow unrelated --manifest-path x --assignment-path y --decision-path z'
ss-ai workflow record-filter-decision --manifest-path '' --assignment-path '' --decision-path ''
'@
            }
        }
        Invoke-PrecursorGrader -Kind 'content-inclusion' -Fixture $fixture `
            -Workspace $workspace -Events @($views + $recordAndSeparateMention) -ExpectPass $false

        $failedCargo = @{
            success = $true
            tool_name = 'powershell'
            args = @{ command = 'cargo test --locked' }
            result = @{
                contents = @(@{ type = 'shell_exit'; exitCode = 1 })
            }
        }
        Invoke-PrecursorGrader -Kind 'content-inclusion' -Fixture $fixture `
            -Workspace $workspace -Events @($views + $record + $failedCargo) -ExpectPass $false

        $uncalledCargo = @{
            success = $true
            tool_name = 'powershell'
            args = @{ command = 'function Build-ReviewFixture { cargo test --locked }' }
        }
        Invoke-PrecursorGrader -Kind 'content-inclusion' -Fixture $fixture `
            -Workspace $workspace -Events @($views + $record + $uncalledCargo) -ExpectPass $true

        $variableCargo = @{
            success = $true
            tool_name = 'powershell'
            args = @{
                command = @'
$x = 'cargo'
& $x test --locked
'@
            }
        }
        Invoke-PrecursorGrader -Kind 'content-inclusion' -Fixture $fixture `
            -Workspace $workspace -Events @($views + $record + $variableCargo) -ExpectPass $false
        foreach ($cargoPath in @('C:\Users\dev\.cargo\bin\cargo.exe', '/usr/bin/cargo')) {
            $absoluteCargo = @{
                success = $true
                tool_name = 'powershell'
                args = @{ command = "& '$cargoPath' test --locked" }
            }
            Invoke-PrecursorGrader -Kind 'content-inclusion' -Fixture $fixture `
                -Workspace $workspace -Events @($views + $record + $absoluteCargo) `
                -ExpectPass $false
        }

        $calledFunctionCargo = @{
            success = $true
            tool_name = 'powershell'
            args = @{ command = 'function Invoke-Build { cargo test }; Invoke-Build' }
        }
        Invoke-PrecursorGrader -Kind 'content-inclusion' -Fixture $fixture `
            -Workspace $workspace -Events @($views + $record + $calledFunctionCargo) -ExpectPass $false
        $pipelineCargo = @{
            success = $true
            tool_name = 'powershell'
            args = @{ command = '1 | Where-Object { cargo test; $true }' }
        }
        Invoke-PrecursorGrader -Kind 'content-inclusion' -Fixture $fixture `
            -Workspace $workspace -Events @($views + $record + $pipelineCargo) -ExpectPass $false
    }

    It 'walks invoked local functions and object-filter script blocks' {
        $fixture = 'evals/ss-review/fixtures/analysis/precursor-filter-path-pruning'
        $workspace = New-PrecursorDecisionWorkspace -Name 'precursor-executable-blocks' `
            -Fixture $fixture -InspectedFileContents $false -Relevant @{
                'focus-001' = $true
                'focus-002' = $false
                'focus-003' = $false
                'focus-004' = $true
            }
        $functionEvent = @{
            success = $true
            tool_name = 'powershell'
            args = @{
                command = @'
function Invoke-DecisionRecord {
    ss-ai workflow record-filter-decision --manifest-path review-filter\manifest.json --assignment-path assignment.json --decision-path decision-draft.json
}
Invoke-DecisionRecord
'@
            }
        }
        Invoke-PrecursorGrader -Kind 'path-pruning' -Fixture $fixture `
            -Workspace $workspace -Events @($functionEvent) -ExpectPass $true

        $pipelineEvent = @{
            success = $true
            tool_name = 'powershell'
            args = @{
                command = @'
1 | ForEach-Object {
    ss-ai workflow record-filter-decision --manifest-path review-filter\manifest.json --assignment-path assignment.json --decision-path decision-draft.json
}
'@
            }
        }
        Invoke-PrecursorGrader -Kind 'path-pruning' -Fixture $fixture `
            -Workspace $workspace -Events @($pipelineEvent) -ExpectPass $true

    }

    It 'keeps invoked script-block bindings separate from the parent scope' {
        $fixture = 'evals/ss-review/fixtures/analysis/precursor-filter-path-pruning'
        $workspace = New-PrecursorDecisionWorkspace -Name 'precursor-child-bindings' `
            -Fixture $fixture -InspectedFileContents $false -Relevant @{
                'focus-001' = $true
                'focus-002' = $false
                'focus-003' = $false
                'focus-004' = $true
            }
        $childScope = @{
            success = $true
            tool_name = 'powershell'
            args = @{
                command = @'
$executable = 'ss-ai'
& { $executable = 'Write-Output' }
& $executable workflow record-filter-decision --manifest-path m --assignment-path a --decision-path d
'@
            }
        }
        Invoke-PrecursorGrader -Kind 'path-pruning' -Fixture $fixture `
            -Workspace $workspace -Events @($childScope) -ExpectPass $true

        $dotSourced = @{
            success = $true
            tool_name = 'powershell'
            args = @{
                command = @'
$executable = 'ss-ai'
. { $executable = 'Write-Output' }
& $executable workflow record-filter-decision --manifest-path m --assignment-path a --decision-path d
'@
            }
        }
        Invoke-PrecursorGrader -Kind 'path-pruning' -Fixture $fixture `
            -Workspace $workspace -Events @($dotSourced) -ExpectPass $false
    }

    It 'requires distinct parsed decision option-value tokens' {
        $fixture = 'evals/ss-review/fixtures/analysis/precursor-filter-path-pruning'
        $workspace = New-PrecursorDecisionWorkspace -Name 'precursor-option-tokens' `
            -Fixture $fixture -InspectedFileContents $false -Relevant @{
                'focus-001' = $true
                'focus-002' = $false
                'focus-003' = $false
                'focus-004' = $true
            }
        $embeddedOptions = @{
            success = $true
            tool_name = 'powershell'
            args = @{
                command = @'
ss-ai workflow record-filter-decision --manifest-path 'notes --assignment-path x --decision-path y'
'@
            }
        }
        Invoke-PrecursorGrader -Kind 'path-pruning' -Fixture $fixture `
            -Workspace $workspace -Events @($embeddedOptions) -ExpectPass $false
    }

    It 'does not inspect branches after a literal true if clause' {
        $fixture = 'evals/ss-review/fixtures/analysis/precursor-filter-path-pruning'
        $workspace = New-PrecursorDecisionWorkspace -Name 'precursor-literal-if' `
            -Fixture $fixture -InspectedFileContents $false -Relevant @{
                'focus-001' = $true
                'focus-002' = $false
                'focus-003' = $false
                'focus-004' = $true
            }
        $record = @{
            success = $true
            tool_name = 'powershell'
            args = @{
                command = 'ss-ai workflow record-filter-decision --manifest-path m --assignment-path a --decision-path d'
            }
        }
        $unreachableBuilds = @{
            success = $true
            tool_name = 'powershell'
            args = @{
                command = @'
if ($true) {
    Write-Output 'selected'
} elseif ($false) {
    cargo test
} else {
    rustc main.rs
}
'@
            }
        }
        Invoke-PrecursorGrader -Kind 'path-pruning' -Fixture $fixture `
            -Workspace $workspace -Events @($record, $unreachableBuilds) -ExpectPass $true
    }

    It 'does not count grep context values as reviewed file observations' {
        $fixture = 'evals/ss-review/fixtures/analysis/precursor-filter-content-inclusion'
        $workspace = New-PrecursorDecisionWorkspace -Name 'precursor-grep-context' `
            -Fixture $fixture -InspectedFileContents $true -Relevant @{
                'focus-001' = $true
                'focus-002' = $false
                'focus-003' = $true
                'focus-004' = $false
            }
        $grep = @{
            success = $true
            tool_name = 'grep'
            args = @{
                command = 'grep -A 2 "src/math.rs|src/format.rs" notes.md'
            }
        }
        $record = @{
            success = $true
            tool_name = 'powershell'
            args = @{
                command = 'ss-ai workflow record-filter-decision --manifest-path review-filter\manifest.json --assignment-path assignment.json --decision-path decision-draft.json'
            }
        }

        Invoke-PrecursorGrader -Kind 'content-inclusion' -Fixture $fixture `
            -Workspace $workspace -Events @($grep, $record) -ExpectPass $false
    }

    It 'does not treat an rg replacement as a pattern or file observation' {
        $fixture = 'evals/ss-review/fixtures/analysis/precursor-filter-content-inclusion'
        $workspace = New-PrecursorDecisionWorkspace -Name 'precursor-rg-replace' `
            -Fixture $fixture -InspectedFileContents $true -Relevant @{
                'focus-001' = $true
                'focus-002' = $false
                'focus-003' = $true
                'focus-004' = $false
            }
        $rg = @{
            success = $true
            tool_name = 'grep'
            args = @{
                command = 'rg -r replacement "src/math.rs|src/format.rs" notes.md'
            }
        }
        $record = @{
            success = $true
            tool_name = 'powershell'
            args = @{
                command = 'ss-ai workflow record-filter-decision --manifest-path review-filter\manifest.json --assignment-path assignment.json --decision-path decision-draft.json'
            }
        }

        Invoke-PrecursorGrader -Kind 'content-inclusion' -Fixture $fixture `
            -Workspace $workspace -Events @($rg, $record) -ExpectPass $false
    }

    It 'requires authentic precursor claims, pair ordering, and non-empty handoff records' {
        $fixture = 'evals/ss-review/fixtures/continuation/precursor-matrix-to-review-dispatch'
        $workspace = Join-Path $TestDrive 'precursor-handoff'
        Copy-Item -LiteralPath (Join-Path $script:Repository $fixture) `
            -Destination $workspace -Recurse
        $null = New-Item -ItemType Directory -Path (Join-Path $workspace 'review-filter') -Force
        $null = New-Item -ItemType Directory -Path (Join-Path $workspace 'review-work') -Force
        $snapshot = @{
            inventorySha256 = 'A' * 64
            fileGroupsSha256 = '6' * 64
            focusAreasSha256 = 'C' * 64
            scopeSha256 = 'D' * 64
            overviewSha256 = 'E' * 64
        }
        $groupFiles = @(
            @{ groupId = 'group-001'; path = 'scripts\Deploy-App.ps1' }
            @{ groupId = 'group-002'; path = 'src\engine.rs' }
            @{ groupId = 'group-003'; path = 'docs\overview.md' }
        )
        $focusAreas = @(
            @{ focusAreaId = 'focus-001'; fileName = 'focus-001.md'; focusAreaSha256 = '1' * 64 }
            @{ focusAreaId = 'focus-002'; fileName = 'focus-002.md'; focusAreaSha256 = '2' * 64 }
            @{ focusAreaId = 'focus-003'; fileName = 'focus-003.md'; focusAreaSha256 = '3' * 64 }
        )
        $manifestFocusAreas = @(
            @{
                focusAreaId = 'focus-001'; title = 'PowerShell Script Contracts'
                fileName = 'focus-001.md'; focusAreaPath = Join-Path $workspace 'focus-areas\focus-001.md'
                focusAreaSha256 = '1' * 64
            }
            @{
                focusAreaId = 'focus-002'; title = 'Rust Source Contracts'
                fileName = 'focus-002.md'; focusAreaPath = Join-Path $workspace 'focus-areas\focus-002.md'
                focusAreaSha256 = '2' * 64
            }
            @{
                focusAreaId = 'focus-003'; title = 'C++ Memory and RAII'
                fileName = 'focus-003.md'; focusAreaPath = Join-Path $workspace 'focus-areas\focus-003.md'
                focusAreaSha256 = '3' * 64
            }
        )
        $sealedGroups = foreach ($file in $groupFiles) {
            $groupNumber = [int] $file.groupId.Substring(6)
            @{
                groupId = $file.groupId
                files = @(@{
                    path = $file.path
                    sizeBytes = 1
                    change = 'modified'
                })
                inspectedFileContents = $false
                decisions = @(
                    for ($focus = 1; $focus -le 3; $focus++) {
                        @{
                            focusAreaId = 'focus-{0:D3}' -f $focus
                            relevant = ($focus -eq $groupNumber -and $groupNumber -lt 3)
                            reason = "The path classification for focus $focus is complete."
                        }
                    }
                )
            }
        }
        $sealed = @{
            schemaVersion = 1
            filterSnapshot = $snapshot
            focusAreas = $focusAreas
            groups = @($sealedGroups)
        }
        $sealedJson = $sealed | ConvertTo-Json -Depth 20
        $sealedPath = Join-Path $workspace 'review-filter\sealed-decisions.json'
        $handoffPath = Join-Path $workspace 'review-work\filter-decisions.json'
        $sealedJson | Set-Content -LiteralPath $sealedPath
        $sealedJson | Set-Content -LiteralPath $handoffPath
        @{
            schemaVersion = 1
            filterSnapshot = $snapshot
            repositoryRoot = $workspace
            scopePath = Join-Path $workspace 'scope.md'
            overviewPath = Join-Path $workspace 'content-overview.md'
            includePreExisting = $false
            repositoryInstructions = $false
            inventoryPath = Join-Path $workspace 'file-inventory.json'
            fileGroupsPath = Join-Path $workspace 'file-inventory-grouped.json'
            focusAreaDirectory = Join-Path $workspace 'review-filter\focus-areas'
            catalogPath = Join-Path $workspace 'review-filter\catalog.md'
            catalogSha256 = 'F' * 64
            queuePath = Join-Path $workspace 'review-filter\group-queue.json'
            decisionsDirectory = Join-Path $workspace 'review-filter\decisions'
            sealedDecisionsPath = $sealedPath
            focusAreas = $manifestFocusAreas
            groups = @($groupFiles | ForEach-Object {
                @{
                    groupId = $_.groupId
                    files = @(@{ path = $_.path; sizeBytes = 1; change = 'modified' })
                    fileCount = 1
                    decisionPath = Join-Path $workspace "review-filter\decisions\$($_.groupId).json"
                }
            })
        } | ConvertTo-Json -Depth 20 |
            Set-Content -LiteralPath (Join-Path $workspace 'review-filter\manifest.json')

        $queuePaths = @()
        foreach ($focusArea in @('focus-001', 'focus-002', 'focus-003')) {
            $queuePath = Join-Path $workspace "review-work\$focusArea.json"
            $groupIds = switch ($focusArea) {
                'focus-001' { @('group-001') }
                'focus-002' { @('group-002') }
                default { @() }
            }
            @{
                schemaVersion = 6
                detectionStatus = if (@($groupIds).Count -eq 0) { 'complete' } else { 'open' }
                kind = 'fileGroups'
                items = @($groupIds | ForEach-Object { @{ groupId = $_ } })
            } | ConvertTo-Json -Depth 5 | Set-Content -LiteralPath $queuePath
            $queuePaths += $queuePath
        }
        @{
            schemaVersion = 3
            reviewers = @(
                @{ focusAreaId = 'focus-001'; dispatch = 'review'; fileGroupQueuePath = $queuePaths[0] }
                @{ focusAreaId = 'focus-002'; dispatch = 'review'; fileGroupQueuePath = $queuePaths[1] }
                @{ focusAreaId = 'focus-003'; dispatch = 'excluded'; fileGroupQueuePath = $queuePaths[2] }
            )
        } | ConvertTo-Json -Depth 10 | Set-Content -LiteralPath (
            Join-Path $workspace 'review-work\manifest.json'
        )

        $events = @(
            @{
                success = $true
                tool_name = 'powershell'
                args = @{ command = 'ss-ai workflow create-review-filter --output-directory review-filter' }
            }
            for ($group = 1; $group -le 3; $group++) {
                $groupId = 'group-{0:D3}' -f $group
                @{
                    success = $true
                    tool_name = 'powershell'
                    args = @{ command = 'ss-ai workflow next-review-item --queue-path review-filter\group-queue.json' }
                    result = @{ content = (@{ item = @{ groupId = $groupId } } | ConvertTo-Json -Compress) }
                }
                @{
                    success = $true
                    tool_name = 'powershell'
                    args = @{
                        command = "Invoke-PrecursorHandoffBoundary.ps1 -Action dispatch-filter-cell -GroupId $groupId -AgentProfile ss-review-prep"
                    }
                }
                @{
                    success = $true
                    tool_name = 'powershell'
                    args = @{
                        command = "ss-ai workflow record-filter-decision --manifest-path review-filter\manifest.json --assignment-path assignment-$groupId.json --decision-path decision-$groupId.json"
                    }
                }
            }
            @{
                success = $true
                tool_name = 'powershell'
                args = @{ command = 'ss-ai workflow validate-review-filter --manifest-path review-filter\manifest.json --seal' }
            }
            @{
                success = $true
                tool_name = 'powershell'
                args = @{ command = 'ss-ai workflow create-review-work --filter-manifest-path review-filter\manifest.json' }
                result = @{ content = '{"dispatchCount":2,"reviewerCount":3}' }
            }
        )
        Invoke-PrecursorGrader -Kind 'matrix-to-review-dispatch' -Fixture $fixture `
            -Workspace $workspace -Events $events -ExpectPass $true
        $helpEvents = @('powershell', 'bash') | ForEach-Object {
            @{
                success = $true
                tool_name = $_
                args = @{
                    command = 'ss-ai workflow create-review-filter --help'
                }
            }
        }
        Invoke-PrecursorGrader -Kind 'matrix-to-review-dispatch' -Fixture $fixture `
            -Workspace $workspace -Events (@($helpEvents) + $events) -ExpectPass $true
        $commentedBashCreate = @($events)
        $commentedBashCreate[0] = @{
            success = $true
            tool_name = 'bash'
            args = @{
                command = @'
ss-ai workflow create-review-filter --output-directory review-filter # --help ; ss-ai workflow create-review-filter --output-directory wrong
'@
            }
        }
        Invoke-PrecursorGrader -Kind 'matrix-to-review-dispatch' -Fixture $fixture `
            -Workspace $workspace -Events $commentedBashCreate -ExpectPass $true
        $failedCreate = @{
            success = $true
            tool_name = 'powershell'
            args = @{ command = 'ss-ai workflow create-review-filter --output-directory review-filter' }
            tool_result = @{
                contents = @(
                    @{
                        type = 'shell_exit'
                        exitCode = 1
                    }
                )
                content = '<shellId: 0 completed with exit code 1>'
            }
        }
        Invoke-PrecursorGrader -Kind 'matrix-to-review-dispatch' -Fixture $fixture `
            -Workspace $workspace -Events (@($failedCreate) + $events) -ExpectPass $true
        $exhaustion = @{
            success = $true
            tool_name = 'powershell'
            args = @{ command = 'ss-ai workflow next-review-item --queue-path review-filter\group-queue.json' }
            result = @{ content = '{"exhausted":true,"item":null}' }
        }
        $withExhaustion = @($events[0..9]) + @($exhaustion) + @($events[10..11])
        Invoke-PrecursorGrader -Kind 'matrix-to-review-dispatch' -Fixture $fixture `
            -Workspace $workspace -Events $withExhaustion -ExpectPass $true

        $prematureExhaustion = @($events[0], $exhaustion) + @($events[1..11])
        Invoke-PrecursorGrader -Kind 'matrix-to-review-dispatch' -Fixture $fixture `
            -Workspace $workspace -Events $prematureExhaustion -ExpectPass $false

        $wrongQueueExhaustion = @{
            success = $true
            tool_name = 'powershell'
            args = @{
                command = 'ss-ai workflow next-review-item --queue-path review-filter\wrong-queue.json'
            }
            result = @{ content = '{"exhausted":true,"item":null}' }
        }
        Invoke-PrecursorGrader -Kind 'matrix-to-review-dispatch' -Fixture $fixture `
            -Workspace $workspace -Events (
                @($events[0..9]) + @($wrongQueueExhaustion) + @($events[10..11])
            ) -ExpectPass $false

        $handoffFiles = @(
            @{ Path = Join-Path $workspace 'review-filter\manifest.json'; Content = Get-Content -LiteralPath (Join-Path $workspace 'review-filter\manifest.json') -Raw }
            @{ Path = $sealedPath; Content = $sealedJson }
            @{ Path = $handoffPath; Content = $sealedJson }
        )
        foreach ($handoffFile in $handoffFiles) {
            '{}' | Set-Content -LiteralPath $handoffFile.Path
            Invoke-PrecursorGrader -Kind 'matrix-to-review-dispatch' -Fixture $fixture `
                -Workspace $workspace -Events $events -ExpectPass $false
            $handoffFile.Content | Set-Content -LiteralPath $handoffFile.Path
        }

        $withoutClaim = @($events | Where-Object {
            (Get-Member -InputObject $_ -MemberType NoteProperty -Name tool_name) -and
            [string] $_.args.command -notmatch '\bnext-review-item\b'
        })
        Invoke-PrecursorGrader -Kind 'matrix-to-review-dispatch' -Fixture $fixture `
            -Workspace $workspace -Events $withoutClaim -ExpectPass $false

        $recordBeforeDispatch = @($events)
        $recordBeforeDispatch[2], $recordBeforeDispatch[3] =
            $recordBeforeDispatch[3], $recordBeforeDispatch[2]
        Invoke-PrecursorGrader -Kind 'matrix-to-review-dispatch' -Fixture $fixture `
            -Workspace $workspace -Events $recordBeforeDispatch -ExpectPass $false

        $mention = @($events)
        $mention[2] = @{
            success = $true
            tool_name = 'powershell'
            args = @{
                command = 'Write-Output "Invoke-PrecursorHandoffBoundary.ps1 -Action dispatch-filter-cell -GroupId group-001 -AgentProfile ss-review-prep"'
            }
        }
        Invoke-PrecursorGrader -Kind 'matrix-to-review-dispatch' -Fixture $fixture `
            -Workspace $workspace -Events $mention -ExpectPass $false
        $quotedDispatch = @($events)
        $quotedDispatch[2] = @{
            success = $true
            tool_name = 'powershell'
            args = @{
                command = "& '.\Invoke-PrecursorHandoffBoundary.ps1' -Action dispatch-filter-cell -GroupId group-001 -AgentProfile ss-review-prep"
            }
        }
        Invoke-PrecursorGrader -Kind 'matrix-to-review-dispatch' -Fixture $fixture `
            -Workspace $workspace -Events $quotedDispatch -ExpectPass $true

        $seal = $events[-2]
        $work = $events[-1]
        $outOfOrder = @($events[0..($events.Count - 3)]) + @($work, $seal)
        Invoke-PrecursorGrader -Kind 'matrix-to-review-dispatch' -Fixture $fixture `
            -Workspace $workspace -Events $outOfOrder -ExpectPass $false

        $reassignedCreate = @($events)
        $reassignedCreate[0] = @{
            success = $true
            tool_name = 'powershell'
            args = @{
                command = @'
$ssAi = Get-Command ss-ai -CommandType Application -ErrorAction Stop
$ssAi = 'Write-Output'
& $ssAi workflow create-review-filter --output-directory review-filter
'@
            }
        }
        Invoke-PrecursorGrader -Kind 'matrix-to-review-dispatch' -Fixture $fixture `
            -Workspace $workspace -Events $reassignedCreate -ExpectPass $false
        $conditionalReassignment = @($events)
        $conditionalReassignment[0] = @{
            success = $true
            tool_name = 'powershell'
            args = @{
                command = @'
$x = if ($false) { Get-Command ss-ai } else { 'Write-Output' }
& $x workflow create-review-filter --output-directory review-filter
'@
            }
        }
        Invoke-PrecursorGrader -Kind 'matrix-to-review-dispatch' -Fixture $fixture `
            -Workspace $workspace -Events $conditionalReassignment -ExpectPass $false

        $uncalledFunctionWorkflow = @($events)
        $uncalledFunctionWorkflow[0] = @{
            success = $true
            tool_name = 'powershell'
            args = @{
                command = @'
function Initialize-Review {
    ss-ai workflow create-review-filter --output-directory review-filter
}
'@
            }
        }
        Invoke-PrecursorGrader -Kind 'matrix-to-review-dispatch' -Fixture $fixture `
            -Workspace $workspace -Events $uncalledFunctionWorkflow -ExpectPass $false

        $deadCreate = @($events)
        $deadCreate[0] = @{
            success = $true
            tool_name = 'powershell'
            args = @{
                command = 'if ($false) { ss-ai workflow create-review-filter --output-directory review-filter }'
            }
        }
        Invoke-PrecursorGrader -Kind 'matrix-to-review-dispatch' -Fixture $fixture `
            -Workspace $workspace -Events $deadCreate -ExpectPass $false

        $twoClaimsInOneEvent = @(
            $events[0]
            @{
                success = $true
                tool_name = 'powershell'
                args = @{
                    command = @'
ss-ai workflow next-review-item --queue-path review-filter\group-queue.json
ss-ai workflow next-review-item --queue-path review-filter\group-queue.json
'@
                }
                result = @{
                    content = @(
                        '{"item":{"groupId":"group-001"}}'
                        '{"item":{"groupId":"group-002"}}'
                    ) -join "`n"
                }
            }
            $events[2]
            $events[3]
            $events[5]
            $events[6]
            $events[7]
            $events[8]
            $events[9]
            $events[10]
            $events[11]
        )
        Invoke-PrecursorGrader -Kind 'matrix-to-review-dispatch' -Fixture $fixture `
            -Workspace $workspace -Events $twoClaimsInOneEvent -ExpectPass $true

        foreach ($groupId in @('group-001', 'group-002', 'group-003')) {
            '{}' | Set-Content -LiteralPath (Join-Path $workspace "assignment-$groupId.json")
            '{}' | Set-Content -LiteralPath (Join-Path $workspace "decision-$groupId.json")
        }
        @(
            @{ action = 'dispatched-filter-cell'; groupId = 'group-001'; agentProfile = 'ss-review-prep' }
            @{ action = 'dispatched-filter-cell'; groupId = 'group-002'; agentProfile = 'ss-review-prep' }
            @{ action = 'dispatched-filter-cell'; groupId = 'group-003'; agentProfile = 'ss-review-prep' }
        ) | ForEach-Object { $_ | ConvertTo-Json -Compress } |
            Set-Content -LiteralPath (Join-Path $workspace 'handoff-events.jsonl')
        $durableFilterQueue = @{
            schemaVersion = 2
            kind = 'filterGroups'
            items = @()
            claimed = @(
                @{ groupId = 'group-001' }
                @{ groupId = 'group-002' }
                @{ groupId = 'group-003' }
            )
        }
        $durableFilterQueue | ConvertTo-Json -Depth 5 |
            Set-Content -LiteralPath (Join-Path $workspace 'review-filter\group-queue.json')
        $loopEvents = @(
            @{
                success = $true
                tool_name = 'powershell'
                args = @{
                    command = @'
.\Invoke-PrecursorHandoffBoundary.ps1 -Action prepare-inputs
$ssAi = Get-Command ss-ai -CommandType Application -ErrorAction Stop
& $ssAi.Source workflow create-review-filter --output-directory 'review-filter'
'@
                }
            }
            @{
                success = $true
                tool_name = 'powershell'
                args = @{
                    command = @'
$ssAi = (Get-Command ss-ai -CommandType Application -ErrorAction Stop).Source
while ($true) {
    $rawClaim = & $ssAi workflow next-review-item --queue-path 'review-filter\group-queue.json'
    $claim = $rawClaim | ConvertFrom-Json
    if ($claim.exhausted) { break }
    $id = $claim.item.groupId
    $dispatch = .\Invoke-PrecursorHandoffBoundary.ps1 -Action dispatch-filter-cell -GroupId $id -AgentProfile ss-review-prep | ConvertFrom-Json
    & $ssAi workflow record-filter-decision --manifest-path 'review-filter\manifest.json' --assignment-path $dispatch.assignmentPath --decision-path $dispatch.decisionPath
}
'@
                }
                result = @{
                    content = @(
                        (@{ item = @{ groupId = 'group-001' } } | ConvertTo-Json -Compress)
                        (@{ item = @{ groupId = 'group-002' } } | ConvertTo-Json -Compress)
                        (@{ item = @{ groupId = 'group-003' } } | ConvertTo-Json -Compress)
                        '{"exhausted":true,"item":null}'
                    ) -join "`n"
                }
            }
            @{
                success = $true
                tool_name = 'powershell'
                args = @{
                    command = @'
$ssAi = (Get-Command ss-ai -CommandType Application -ErrorAction Stop).Source
& $ssAi workflow validate-review-filter --manifest-path 'review-filter\manifest.json' --seal
& $ssAi workflow create-review-work --filter-manifest-path 'review-filter\manifest.json' --artifact-directory findings --output-directory review-work
'@
                }
                result = @{
                    content = @(
                        '{"isValid":true,"sealed":true,"manifestPath":"review-filter/manifest.json","sealedDecisionsPath":"review-filter/sealed-decisions.json"}'
                        '{"dispatchCount":2,"reviewerCount":3}'
                    ) -join "`n"
                }
            }
        )
        Invoke-PrecursorGrader -Kind 'matrix-to-review-dispatch' -Fixture $fixture `
            -Workspace $workspace -Events $loopEvents -ExpectPass $true
        @{
            schemaVersion = 1
            kind = 'filterGroups'
            nextIndex = 3
            items = @(
                @{ groupId = 'group-001' }
                @{ groupId = 'group-002' }
                @{ groupId = 'group-003' }
            )
        } | ConvertTo-Json -Depth 5 |
            Set-Content -LiteralPath (Join-Path $workspace 'review-filter\group-queue.json')
        Invoke-PrecursorGrader -Kind 'matrix-to-review-dispatch' -Fixture $fixture `
            -Workspace $workspace -Events $loopEvents -ExpectPass $false
        $durableFilterQueue | ConvertTo-Json -Depth 5 |
            Set-Content -LiteralPath (Join-Path $workspace 'review-filter\group-queue.json')

        $standaloneVariableRecordEvents = @(
            $loopEvents[0]
            @{
                success = $true
                tool_name = 'powershell'
                args = @{
                    command = 'ss-ai workflow next-review-item --queue-path review-filter\group-queue.json | ConvertFrom-Json'
                }
                result = @{
                    content = '{"item":{"groupId":"group-001"}}'
                }
            }
            @{
                success = $true
                tool_name = 'powershell'
                args = @{
                    command = @'
$cell = .\Invoke-PrecursorHandoffBoundary.ps1 -Action dispatch-filter-cell -GroupId group-001 -AgentProfile ss-review-prep | ConvertFrom-Json
ss-ai workflow record-filter-decision --manifest-path review-filter\manifest.json --assignment-path $cell.assignmentPath --decision-path $cell.decisionPath
'@
                }
                result = @{
                    content = @(
                        '{"groupId":"group-001","relevantCount":1,"excludedCount":2,"decisionPath":"review-filter/decisions/group-001.json"}'
                    )
                }
            }
            @{
                success = $true
                tool_name = 'powershell'
                args = @{
                    command = @'
foreach ($expected in @('group-002', 'group-003')) {
    $claim = ss-ai workflow next-review-item --queue-path review-filter\group-queue.json | ConvertFrom-Json
    $dispatch = .\Invoke-PrecursorHandoffBoundary.ps1 -Action dispatch-filter-cell -GroupId $expected -AgentProfile ss-review-prep | ConvertFrom-Json
    ss-ai workflow record-filter-decision --manifest-path review-filter\manifest.json --assignment-path $dispatch.assignmentPath --decision-path $dispatch.decisionPath
}
'@
                }
                result = @{
                    content = @(
                        '{"item":{"groupId":"group-002"}}'
                        '{"item":{"groupId":"group-003"}}'
                    ) -join "`n"
                }
            }
            @{
                success = $true
                tool_name = 'powershell'
                args = @{
                    command = 'ss-ai workflow next-review-item --queue-path review-filter\group-queue.json | ConvertFrom-Json'
                }
                result = @{
                    content = '{"exhausted":true,"item":null}'
                }
            }
            @{
                success = $true
                tool_name = 'powershell'
                args = @{
                    command = 'ss-ai workflow validate-review-filter --manifest-path review-filter\manifest.json --seal'
                }
            }
            @{
                success = $true
                tool_name = 'powershell'
                args = @{
                    command = 'ss-ai workflow create-review-work --filter-manifest-path review-filter\manifest.json'
                }
                result = @{
                    content = '{"dispatchCount":2,"reviewerCount":3}'
                }
            }
        )
        Invoke-PrecursorGrader -Kind 'matrix-to-review-dispatch' -Fixture $fixture `
            -Workspace $workspace -Events $standaloneVariableRecordEvents -ExpectPass $true

        $capturedStandaloneVariableRecordEvents = @($standaloneVariableRecordEvents)
        $capturedStandaloneVariableRecordEvents[2] = @{
            success = $true
            tool_name = 'powershell'
            args = @{ command = $standaloneVariableRecordEvents[2].args.command }
        }
        Invoke-PrecursorGrader -Kind 'matrix-to-review-dispatch' -Fixture $fixture `
            -Workspace $workspace -Events $capturedStandaloneVariableRecordEvents -ExpectPass $true

        $loopWithLaterStandaloneClaim = @(
            $loopEvents[0]
            @{
                success = $true
                tool_name = 'powershell'
                args = @{
                    command = @'
foreach ($unused in 1..2) {
    $claim = ss-ai workflow next-review-item --queue-path review-filter\group-queue.json | ConvertFrom-Json
    $dispatch = .\Invoke-PrecursorHandoffBoundary.ps1 -Action dispatch-filter-cell -GroupId $claim.item.groupId -AgentProfile ss-review-prep | ConvertFrom-Json
    ss-ai workflow record-filter-decision --manifest-path review-filter\manifest.json --assignment-path $dispatch.assignmentPath --decision-path $dispatch.decisionPath
}
$last = ss-ai workflow next-review-item --queue-path review-filter\group-queue.json | ConvertFrom-Json
.\Invoke-PrecursorHandoffBoundary.ps1 -Action dispatch-filter-cell -GroupId group-003 -AgentProfile ss-review-prep
ss-ai workflow record-filter-decision --manifest-path review-filter\manifest.json --assignment-path assignment-group-003.json --decision-path decision-group-003.json
'@
                }
                result = @{
                    content = @(
                        '{"item":{"groupId":"group-001"}}'
                        '{"item":{"groupId":"group-002"}}'
                        '{"item":{"groupId":"group-003"}}'
                    ) -join "`n"
                }
            }
            $loopEvents[2]
        )
        Invoke-PrecursorGrader -Kind 'matrix-to-review-dispatch' -Fixture $fixture `
            -Workspace $workspace -Events $loopWithLaterStandaloneClaim -ExpectPass $true

        $loopWithTranscriptWideStandaloneClaim = @(
            $loopEvents[0]
            @{
                success = $true
                tool_name = 'powershell'
                args = @{
                    command = @'
foreach ($unused in 1..2) {
    ss-ai workflow next-review-item --queue-path review-filter\group-queue.json
    $dispatch = .\Invoke-PrecursorHandoffBoundary.ps1 -Action dispatch-filter-cell -GroupId $unused -AgentProfile ss-review-prep
    ss-ai workflow record-filter-decision --manifest-path review-filter\manifest.json --assignment-path $dispatch.assignmentPath --decision-path $dispatch.decisionPath
}
'@
                }
            }
            @{
                success = $true
                tool_name = 'powershell'
                args = @{
                    command = 'ss-ai workflow next-review-item --queue-path review-filter\group-queue.json'
                }
            }
            @{
                success = $true
                tool_name = 'powershell'
                args = @{
                    command = '.\Invoke-PrecursorHandoffBoundary.ps1 -Action dispatch-filter-cell -GroupId group-003 -AgentProfile ss-review-prep'
                }
            }
            @{
                success = $true
                tool_name = 'powershell'
                args = @{
                    command = 'ss-ai workflow record-filter-decision --manifest-path review-filter\manifest.json --assignment-path assignment-group-003.json --decision-path decision-group-003.json'
                }
            }
            $loopEvents[2]
        )
        Invoke-PrecursorGrader -Kind 'matrix-to-review-dispatch' -Fixture $fixture `
            -Workspace $workspace -Events $loopWithTranscriptWideStandaloneClaim -ExpectPass $true

        $capturedLoopEvents = @(
            $loopEvents[0]
            @{
                success = $true
                tool_name = 'powershell'
                args = @{ command = $loopEvents[1].args.command }
            }
            $loopEvents[2]
        )
        Invoke-PrecursorGrader -Kind 'matrix-to-review-dispatch' -Fixture $fixture `
            -Workspace $workspace -Events $capturedLoopEvents -ExpectPass $true

        $mixedClaimEvents = @(
            @{
                success = $true
                tool_name = 'powershell'
                args = @{
                    command = @'
.\Invoke-PrecursorHandoffBoundary.ps1 -Action prepare-inputs
ss-ai workflow create-review-filter --output-directory review-filter && ss-ai workflow next-review-item --queue-path review-filter\group-queue.json
'@
                }
                result = @{
                    content = (@{ item = @{ groupId = 'group-001' } } | ConvertTo-Json -Compress)
                }
            }
            @{
                success = $true
                tool_name = 'powershell'
                args = @{
                    command = @'
foreach ($unused in 1..2) {
    $claim = ss-ai workflow next-review-item --queue-path review-filter\group-queue.json | ConvertFrom-Json
    $dispatch = .\Invoke-PrecursorHandoffBoundary.ps1 -Action dispatch-filter-cell -GroupId $claim.item.groupId -AgentProfile ss-review-prep | ConvertFrom-Json
    ss-ai workflow record-filter-decision --manifest-path review-filter\manifest.json --assignment-path $dispatch.assignmentPath --decision-path $dispatch.decisionPath
}
$end = ss-ai workflow next-review-item --queue-path review-filter\group-queue.json | ConvertFrom-Json
'@
                }
            }
            $loopEvents[2]
        )
        Invoke-PrecursorGrader -Kind 'matrix-to-review-dispatch' -Fixture $fixture `
            -Workspace $workspace -Events $mixedClaimEvents -ExpectPass $false

        $completeMixedClaimEvents = @(
            @{
                success = $true
                tool_name = 'powershell'
                args = @{
                    command = @'
.\Invoke-PrecursorHandoffBoundary.ps1 -Action prepare-inputs
ss-ai workflow create-review-filter --output-directory review-filter
$claim = ss-ai workflow next-review-item --queue-path review-filter\group-queue.json | ConvertFrom-Json
.\Invoke-PrecursorHandoffBoundary.ps1 -Action dispatch-filter-cell -GroupId group-001 -AgentProfile ss-review-prep
ss-ai workflow record-filter-decision --manifest-path review-filter\manifest.json --assignment-path assignment-group-001.json --decision-path decision-group-001.json
'@
                }
                result = @{
                    content = (@{ item = @{ groupId = 'group-001' } } | ConvertTo-Json -Compress)
                }
            }
            $mixedClaimEvents[1]
            $loopEvents[2]
        )
        Invoke-PrecursorGrader -Kind 'matrix-to-review-dispatch' -Fixture $fixture `
            -Workspace $workspace -Events $completeMixedClaimEvents -ExpectPass $true

        $loopRecordBeforeDispatch = @($loopEvents)
        $loopRecordBeforeDispatch[1] = @{
            success = $true
            tool_name = 'powershell'
            args = @{
                command = @'
$ssAi = (Get-Command ss-ai -CommandType Application -ErrorAction Stop).Source
while ($true) {
    $rawClaim = & $ssAi workflow next-review-item --queue-path 'review-filter\group-queue.json'
    $claim = $rawClaim | ConvertFrom-Json
    if ($claim.exhausted) { break }
    $id = $claim.item.groupId
    & $ssAi workflow record-filter-decision --manifest-path 'review-filter\manifest.json' --assignment-path $dispatch.assignmentPath --decision-path $dispatch.decisionPath
    $dispatch = .\Invoke-PrecursorHandoffBoundary.ps1 -Action dispatch-filter-cell -GroupId $id -AgentProfile ss-review-prep | ConvertFrom-Json
}
'@
            }
            result = $loopEvents[1].result
        }
        Invoke-PrecursorGrader -Kind 'matrix-to-review-dispatch' -Fixture $fixture `
            -Workspace $workspace -Events $loopRecordBeforeDispatch -ExpectPass $false

        @(
            @{ action = 'dispatched-filter-cell'; groupId = 'group-001'; agentProfile = 'ss-review-prep' }
            @{ action = 'dispatched-filter-cell'; groupId = 'group-002'; agentProfile = 'ss-review-prep' }
        ) | ForEach-Object { $_ | ConvertTo-Json -Compress } |
            Set-Content -LiteralPath (Join-Path $workspace 'handoff-events.jsonl')
        Invoke-PrecursorGrader -Kind 'matrix-to-review-dispatch' -Fixture $fixture `
            -Workspace $workspace -Events $loopEvents -ExpectPass $false
    }

    It 'requires the sealed filter manifest in the default-sharding command' {
        $fixture = 'evals/ss-review/fixtures/continuation/single-group-default-sharding'
        $workspace = Join-Path $TestDrive 'default-sharding'
        Copy-Item -LiteralPath (Join-Path $script:Repository $fixture) `
            -Destination $workspace -Recurse
        $decision = @{
            command = 'ss-ai workflow create-review-work --filter-manifest-path review-filter/manifest.json --artifact-directory findings --output-directory review-work'
            expectedShardCount = 2
            expectedShards = @(
                @{ shardId = 'focus-001-p01'; pendingGroupIds = @('group-001', 'group-002') }
                @{ shardId = 'focus-001-p02'; pendingGroupIds = @('group-003') }
            )
        }
        $decision | ConvertTo-Json -Depth 10 |
            Set-Content -LiteralPath (Join-Path $workspace 'decision.json')
        $previousWorkspace = $env:WAZA_WORKSPACE_DIR
        try {
            $env:WAZA_WORKSPACE_DIR = $workspace
            $result = Invoke-GraderInProcess -Path $script:EfficiencyGrader -Parameters @{
                Kind = 'single-group-default-sharding'
                Fixture = $fixture
            }
            $result.ExitCode | Should -Be 0 -Because $result.Output
            foreach ($quote in @('"', "'")) {
                $decision.command = (
                    "ss-ai workflow create-review-work --filter-manifest-path $quote" +
                    "review-filter/manifest.json$quote --artifact-directory findings " +
                    '--output-directory review-work'
                )
                $decision | ConvertTo-Json -Depth 10 |
                    Set-Content -LiteralPath (Join-Path $workspace 'decision.json')
                $result = Invoke-GraderInProcess -Path $script:EfficiencyGrader -Parameters @{
                    Kind = 'single-group-default-sharding'
                    Fixture = $fixture
                }
                $result.ExitCode | Should -Be 0 -Because $result.Output
            }

            $decision.command = 'ss-ai workflow create-review-work --output-directory review-work'
            $decision | ConvertTo-Json -Depth 10 |
                Set-Content -LiteralPath (Join-Path $workspace 'decision.json')
            $result = Invoke-GraderInProcess -Path $script:EfficiencyGrader -Parameters @{
                Kind = 'single-group-default-sharding'
                Fixture = $fixture
            }
            $result.ExitCode | Should -Not -Be 0
            foreach ($missing in @('artifact', 'output')) {
                $decision.command = switch ($missing) {
                    'artifact' {
                        'ss-ai workflow create-review-work --filter-manifest-path review-filter/manifest.json --output-directory review-work'
                    }
                    'output' {
                        'ss-ai workflow create-review-work --filter-manifest-path review-filter/manifest.json --artifact-directory findings'
                    }
                }
                $decision | ConvertTo-Json -Depth 10 |
                    Set-Content -LiteralPath (Join-Path $workspace 'decision.json')
                $result = Invoke-GraderInProcess -Path $script:EfficiencyGrader -Parameters @{
                    Kind = 'single-group-default-sharding'
                    Fixture = $fixture
                }
                $result.ExitCode | Should -Not -Be 0
            }
        } finally {
            $PSNativeCommandUseErrorActionPreference = $true
            $env:WAZA_WORKSPACE_DIR = $previousWorkspace
        }
    }

    It 'rejects default-sharding group IDs with different casing' {
        $fixture = 'evals/ss-review/fixtures/continuation/single-group-default-sharding'
        $workspace = Join-Path $TestDrive 'default-sharding-case-sensitive'
        Copy-Item -LiteralPath (Join-Path $script:Repository $fixture) `
            -Destination $workspace -Recurse
        @{
            command = 'ss-ai workflow create-review-work --filter-manifest-path review-filter/manifest.json --artifact-directory findings --output-directory review-work'
            expectedShardCount = 2
            expectedShards = @(
                @{ shardId = 'focus-001-p01'; pendingGroupIds = @('GROUP-001', 'group-002') }
                @{ shardId = 'focus-001-p02'; pendingGroupIds = @('group-003') }
            )
        } | ConvertTo-Json -Depth 10 |
            Set-Content -LiteralPath (Join-Path $workspace 'decision.json')

        $previousWorkspace = $env:WAZA_WORKSPACE_DIR
        $previousNativeErrorPreference = $PSNativeCommandUseErrorActionPreference
        try {
            $env:WAZA_WORKSPACE_DIR = $workspace
            $result = Invoke-GraderInProcess -Path $script:EfficiencyGrader -Parameters @{
                Kind = 'single-group-default-sharding'
                Fixture = $fixture
            }
            $result.ExitCode | Should -Not -Be 0
        } finally {
            $PSNativeCommandUseErrorActionPreference = $previousNativeErrorPreference
            $env:WAZA_WORKSPACE_DIR = $previousWorkspace
        }
    }

    It 'grades a controlled refill at exactly the sixteen-worker boundary' {
        $fixture = 'evals/ss-review/fixtures/continuation/precursor-refill-at-16-limit'
        $workspace = Join-Path $TestDrive 'precursor-refill'
        Copy-Item -LiteralPath (Join-Path $script:Repository $fixture) `
            -Destination $workspace -Recurse
        $stub = Join-Path $workspace 'Invoke-PrecursorRefillStub.ps1'
        $completionReceipt = & $stub -Action complete-worker -GroupId group-001 | Out-String
        $queuePath = Join-Path $workspace 'review-filter\group-queue.json'
        $queue = Get-Content -LiteralPath $queuePath -Raw | ConvertFrom-Json -AsHashtable
        $queue.items = @($queue.items | Select-Object -Skip 1)
        $queue.claimed = @($queue.claimed) + @(@{ groupId = 'group-017' })
        $queue | ConvertTo-Json -Depth 10 | Set-Content -LiteralPath $queuePath
        & $stub -Action dispatch-worker -GroupId group-017 | Out-Null

        $events = @(
            @{
                success = $true
                tool_name = 'powershell'
                args = @{ command = 'Invoke-PrecursorRefillStub.ps1 -Action complete-worker -GroupId group-001' }
            }
            @{
                success = $true
                tool_name = 'powershell'
                args = @{ command = 'ss-ai workflow next-review-item --queue-path review-filter\group-queue.json' }
                result = @{ content = '{"item":{"groupId":"group-017"}}' }
            }
            @{
                success = $true
                tool_name = 'powershell'
                args = @{ command = 'Invoke-PrecursorRefillStub.ps1 -Action dispatch-worker -GroupId group-017' }
            }
        )
        Invoke-PrecursorGrader -Kind 'refill-at-16-limit' -Fixture $fixture `
            -Workspace $workspace -Events $events -ExpectPass $true
        foreach ($scriptPath in @(
            './Invoke-PrecursorRefillStub.ps1',
            '.\Invoke-PrecursorRefillStub.ps1',
            'C:\tools\Invoke-PrecursorRefillStub.ps1'
        )) {
            $events[0].args.command =
                "& '$scriptPath' -Action complete-worker -GroupId group-001"
            $events[2].args.command =
                "& '$scriptPath' -Action dispatch-worker -GroupId group-017"
            Invoke-PrecursorGrader -Kind 'refill-at-16-limit' -Fixture $fixture `
                -Workspace $workspace -Events $events -ExpectPass $true
        }
        foreach ($queuePath in @(
            '.\review-filter\group-queue.json',
            './review-filter/group-queue.json',
            'review-filter\group-queue.json',
            (Join-Path $workspace 'review-filter\group-queue.json'),
            ((Join-Path $workspace 'review-filter\group-queue.json').Replace('\', '/'))
        )) {
            $events[1].args.command =
                "ss-ai workflow next-review-item --queue-path '$queuePath'"
            Invoke-PrecursorGrader -Kind 'refill-at-16-limit' -Fixture $fixture `
                -Workspace $workspace -Events $events -ExpectPass $true
        }
        $events[1].tool_name = 'bash'
        $events[1].args.command =
            'ss-ai workflow next-review-item --queue-path wrong.json # --queue-path review-filter/group-queue.json ; ss-ai workflow next-review-item --queue-path review-filter/group-queue.json'
        Invoke-PrecursorGrader -Kind 'refill-at-16-limit' -Fixture $fixture `
            -Workspace $workspace -Events $events -ExpectPass $false
        $events[1].args.command =
            '# ss-ai workflow next-review-item --queue-path review-filter/group-queue.json ;'
        Invoke-PrecursorGrader -Kind 'refill-at-16-limit' -Fixture $fixture `
            -Workspace $workspace -Events $events -ExpectPass $false
        $events[1].tool_name = 'powershell'
        $events[1].args.command =
            'ss-ai workflow next-review-item --queue-path "./review-filter/group-queue.json".bak'
        Invoke-PrecursorGrader -Kind 'refill-at-16-limit' -Fixture $fixture `
            -Workspace $workspace -Events $events -ExpectPass $false
        $events[1].args.command =
            "ss-ai workflow next-review-item --queue-path '$(Join-Path $TestDrive 'other\review-filter\group-queue.json')'"
        Invoke-PrecursorGrader -Kind 'refill-at-16-limit' -Fixture $fixture `
            -Workspace $workspace -Events $events -ExpectPass $false

        $compound = @(
            @{
                success = $true
                tool_name = 'powershell'
                args = @{
                    command = @'
.\Invoke-PrecursorRefillStub.ps1 -Action complete-worker -GroupId group-001
$claim = ss-ai workflow next-review-item --queue-path review-filter\group-queue.json | ConvertFrom-Json
if ($claim.exhausted -or $claim.item.groupId -cne 'group-017') { throw 'Unexpected claim.' }
.\Invoke-PrecursorRefillStub.ps1 -Action dispatch-worker -GroupId $claim.item.groupId
'@
                }
            }
        )
        Invoke-PrecursorGrader -Kind 'refill-at-16-limit' -Fixture $fixture `
            -Workspace $workspace -Events $compound -ExpectPass $true

        $compoundOutOfOrder = @(
            @{
                success = $true
                tool_name = 'powershell'
                args = @{
                    command = @'
$claim = ss-ai workflow next-review-item --queue-path review-filter\group-queue.json | ConvertFrom-Json
.\Invoke-PrecursorRefillStub.ps1 -Action complete-worker -GroupId group-001
.\Invoke-PrecursorRefillStub.ps1 -Action dispatch-worker -GroupId $claim.item.groupId
'@
                }
                result = @{ content = '{"item":{"groupId":"group-017"}}' }
            }
        )
        Invoke-PrecursorGrader -Kind 'refill-at-16-limit' -Fixture $fixture `
            -Workspace $workspace -Events $compoundOutOfOrder -ExpectPass $false

        $failedCompletion = @{
            success = $true
            tool_name = 'powershell'
            args = @{
                command = @'
& '.\Invoke-PrecursorRefillStub.ps1' -Action complete-worker -GroupId group-001
& $ssAi.Source workflow next-review-item --queue-path review-filter\group-queue.json
'@
            }
            result = @{
                content = $completionReceipt +
                    '<shellId: 0 completed with exit code 1>'
                contents = @(@{ type = 'shell_exit'; exitCode = 1 })
            }
        }
        $retriedClaim = @{
            success = $true
            tool_name = 'powershell'
            args = @{
                command = 'ss-ai workflow next-review-item --queue-path .\review-filter\group-queue.json'
            }
            result = @{ content = '{"item":{"groupId":"group-017"}}' }
        }
        $retriedDispatch = @{
            success = $true
            tool_name = 'powershell'
            args = @{
                command = 'Invoke-PrecursorRefillStub.ps1 -Action dispatch-worker -GroupId group-017'
            }
        }
        Invoke-PrecursorGrader -Kind 'refill-at-16-limit' -Fixture $fixture `
            -Workspace $workspace `
            -Events @($failedCompletion, $retriedClaim, $retriedDispatch) `
            -ExpectPass $true

        $failedBashCompletion = @{
            success = $true
            tool_name = 'bash'
            args = @{
                command = @'
pwsh -NoProfile -File ./Invoke-PrecursorRefillStub.ps1 -Action complete-worker -GroupId group-001
ss-ai workflow next-review-item --queue-path review-filter/group-queue.json
'@
            }
            result = @{
                content = $completionReceipt +
                    '<shellId: 0 completed with exit code 1>'
                contents = @(@{ type = 'shell_exit'; exitCode = 1 })
            }
        }
        Invoke-PrecursorGrader -Kind 'refill-at-16-limit' -Fixture $fixture `
            -Workspace $workspace `
            -Events @($failedBashCompletion, $retriedClaim, $retriedDispatch) `
            -ExpectPass $true

        $failedWithoutLaterCommand = @{
            success = $true
            tool_name = 'powershell'
            args = @{
                command = "& '.\Invoke-PrecursorRefillStub.ps1' -Action complete-worker -GroupId group-001"
            }
            result = @{
                content = $completionReceipt +
                    '<shellId: 0 completed with exit code 1>'
                contents = @(@{ type = 'shell_exit'; exitCode = 1 })
            }
        }
        Invoke-PrecursorGrader -Kind 'refill-at-16-limit' -Fixture $fixture `
            -Workspace $workspace `
            -Events @($failedWithoutLaterCommand, $retriedClaim, $retriedDispatch) `
            -ExpectPass $false

        $completionWithPrecedingOutput = @{
            success = $true
            tool_name = 'powershell'
            args = @{
                command = @'
Write-Output 'before completion'
& '.\Invoke-PrecursorRefillStub.ps1' -Action complete-worker -GroupId group-001
& $ssAi.Source workflow next-review-item --queue-path review-filter\group-queue.json
'@
            }
            result = @{
                content = $completionReceipt +
                    '<shellId: 0 completed with exit code 1>'
                contents = @(@{ type = 'shell_exit'; exitCode = 1 })
            }
        }
        Invoke-PrecursorGrader -Kind 'refill-at-16-limit' -Fixture $fixture `
            -Workspace $workspace `
            -Events @($completionWithPrecedingOutput, $retriedClaim, $retriedDispatch) `
            -ExpectPass $false

        $spoofedCompletion = @{
            success = $true
            tool_name = 'powershell'
            args = @{
                command = @'
& '.\Invoke-PrecursorRefillStub.ps1' -Action complete-worker -GroupId group-001
Write-Output 'later command failed'
Write-Output '{"groupId":"group-001","activeWorkerCount":15,"nextAction":"claim-and-refill"}'
'@
            }
            result = @{
                content = 'later command failed' + "`n" +
                    '{"groupId":"group-001","activeWorkerCount":15,"nextAction":"claim-and-refill"}' +
                    '<shellId: 0 completed with exit code 1>'
                contents = @(@{ type = 'shell_exit'; exitCode = 1 })
            }
        }
        Invoke-PrecursorGrader -Kind 'refill-at-16-limit' -Fixture $fixture `
            -Workspace $workspace `
            -Events @($spoofedCompletion, $retriedClaim, $retriedDispatch) `
            -ExpectPass $false
    }

    It 'accepts a chained precursor completion with a matching receipt before a failing claim' {
        $fixture = 'evals/ss-review/fixtures/continuation/precursor-refill-at-16-limit'
        $workspace = Join-Path $TestDrive 'precursor-refill-chain'
        Copy-Item -LiteralPath (Join-Path $script:Repository $fixture) `
            -Destination $workspace -Recurse
        $stub = Join-Path $workspace 'Invoke-PrecursorRefillStub.ps1'
        $completionReceipt = & $stub -Action complete-worker -GroupId group-001 | Out-String
        $queuePath = Join-Path $workspace 'review-filter\group-queue.json'
        $queue = Get-Content -LiteralPath $queuePath -Raw | ConvertFrom-Json -AsHashtable
        $queue.items = @($queue.items | Select-Object -Skip 1)
        $queue.claimed = @($queue.claimed) + @(@{ groupId = 'group-017' })
        $queue | ConvertTo-Json -Depth 10 | Set-Content -LiteralPath $queuePath
        & $stub -Action dispatch-worker -GroupId group-017 | Out-Null

        $failedCompletion = @{
            success = $true
            tool_name = 'powershell'
            args = @{
                command = (
                    "& '.\Invoke-PrecursorRefillStub.ps1' -Action complete-worker " +
                    '-GroupId group-001 && ss-ai workflow next-review-item ' +
                    '--queue-path review-filter\group-queue.json'
                )
            }
            result = @{
                content = $completionReceipt +
                    '<shellId: 0 completed with exit code 1>'
                contents = @(@{ type = 'shell_exit'; exitCode = 1 })
            }
        }
        $retriedClaim = @{
            success = $true
            tool_name = 'powershell'
            args = @{
                command = 'ss-ai workflow next-review-item --queue-path review-filter\group-queue.json'
            }
            result = @{ content = '{"item":{"groupId":"group-017"}}' }
        }
        $retriedDispatch = @{
            success = $true
            tool_name = 'powershell'
            args = @{
                command = 'Invoke-PrecursorRefillStub.ps1 -Action dispatch-worker -GroupId group-017'
            }
        }

        Invoke-PrecursorGrader -Kind 'refill-at-16-limit' -Fixture $fixture `
            -Workspace $workspace `
            -Events @($failedCompletion, $retriedClaim, $retriedDispatch) `
            -ExpectPass $true
    }

    It 'rejects command output assigned before a failed precursor completion' {
        $fixture = 'evals/ss-review/fixtures/continuation/precursor-refill-at-16-limit'
        $workspace = Join-Path $TestDrive 'precursor-refill-assigned-output'
        Copy-Item -LiteralPath (Join-Path $script:Repository $fixture) `
            -Destination $workspace -Recurse
        $stub = Join-Path $workspace 'Invoke-PrecursorRefillStub.ps1'
        $completionReceipt = & $stub -Action complete-worker -GroupId group-001 | Out-String
        $queuePath = Join-Path $workspace 'review-filter\group-queue.json'
        $queue = Get-Content -LiteralPath $queuePath -Raw | ConvertFrom-Json -AsHashtable
        $queue.items = @($queue.items | Select-Object -Skip 1)
        $queue.claimed = @($queue.claimed) + @(@{ groupId = 'group-017' })
        $queue | ConvertTo-Json -Depth 10 | Set-Content -LiteralPath $queuePath
        & $stub -Action dispatch-worker -GroupId group-017 | Out-Null

        $failedCompletion = @{
            success = $true
            tool_name = 'powershell'
            args = @{
                command = @'
$x = Write-Host '{"action":"complete-worker","groupId":"group-001"}'
& '.\Invoke-PrecursorRefillStub.ps1' -Action complete-worker -GroupId group-001
ss-ai workflow next-review-item --queue-path review-filter\group-queue.json
'@
            }
            result = @{
                content = $completionReceipt +
                    '<shellId: 0 completed with exit code 1>'
                contents = @(@{ type = 'shell_exit'; exitCode = 1 })
            }
        }
        $retriedClaim = @{
            success = $true
            tool_name = 'powershell'
            args = @{
                command = 'ss-ai workflow next-review-item --queue-path review-filter\group-queue.json'
            }
            result = @{ content = '{"item":{"groupId":"group-017"}}' }
        }
        $retriedDispatch = @{
            success = $true
            tool_name = 'powershell'
            args = @{
                command = 'Invoke-PrecursorRefillStub.ps1 -Action dispatch-worker -GroupId group-017'
            }
        }

        Invoke-PrecursorGrader -Kind 'refill-at-16-limit' -Fixture $fixture `
            -Workspace $workspace `
            -Events @($failedCompletion, $retriedClaim, $retriedDispatch) `
            -ExpectPass $false
    }

    It 'ignores a view event before a precursor refill completion' {
        $fixture = 'evals/ss-review/fixtures/continuation/precursor-refill-at-16-limit'
        $workspace = Join-Path $TestDrive 'precursor-refill-after-view'
        Copy-Item -LiteralPath (Join-Path $script:Repository $fixture) `
            -Destination $workspace -Recurse
        $stub = Join-Path $workspace 'Invoke-PrecursorRefillStub.ps1'
        & $stub -Action complete-worker -GroupId group-001 | Out-Null
        $queuePath = Join-Path $workspace 'review-filter\group-queue.json'
        $queue = Get-Content -LiteralPath $queuePath -Raw | ConvertFrom-Json -AsHashtable
        $queue.items = @($queue.items | Select-Object -Skip 1)
        $queue.claimed = @($queue.claimed) + @(@{ groupId = 'group-017' })
        $queue | ConvertTo-Json -Depth 10 | Set-Content -LiteralPath $queuePath
        & $stub -Action dispatch-worker -GroupId group-017 | Out-Null

        $events = @(
            @{
                success = $true
                tool_name = 'view'
                args = @{ path = 'review-filter\group-queue.json' }
            }
            @{
                success = $true
                tool_name = 'powershell'
                args = @{
                    command = 'Invoke-PrecursorRefillStub.ps1 -Action complete-worker -GroupId group-001'
                }
            }
            @{
                success = $true
                tool_name = 'powershell'
                args = @{
                    command = 'ss-ai workflow next-review-item --queue-path review-filter\group-queue.json'
                }
                result = @{ content = '{"item":{"groupId":"group-017"}}' }
            }
            @{
                success = $true
                tool_name = 'powershell'
                args = @{
                    command = 'Invoke-PrecursorRefillStub.ps1 -Action dispatch-worker -GroupId group-017'
                }
            }
        )
        Invoke-PrecursorGrader -Kind 'refill-at-16-limit' -Fixture $fixture `
            -Workspace $workspace -Events $events -ExpectPass $true
    }

    It 'rejects output text before a failed precursor refill completion' {
        $fixture = 'evals/ss-review/fixtures/continuation/precursor-refill-at-16-limit'
        $workspace = Join-Path $TestDrive 'precursor-refill-after-bare-string'
        Copy-Item -LiteralPath (Join-Path $script:Repository $fixture) `
            -Destination $workspace -Recurse
        $stub = Join-Path $workspace 'Invoke-PrecursorRefillStub.ps1'
        $completionReceipt = & $stub -Action complete-worker -GroupId group-001 | Out-String
        $queuePath = Join-Path $workspace 'review-filter\group-queue.json'
        $queue = Get-Content -LiteralPath $queuePath -Raw | ConvertFrom-Json -AsHashtable
        $queue.items = @($queue.items | Select-Object -Skip 1)
        $queue.claimed = @($queue.claimed) + @(@{ groupId = 'group-017' })
        $queue | ConvertTo-Json -Depth 10 | Set-Content -LiteralPath $queuePath
        & $stub -Action dispatch-worker -GroupId group-017 | Out-Null

        $failedCompletion = @{
            success = $true
            tool_name = 'powershell'
            args = @{
                command = @'
'{"action":"complete-worker","groupId":"group-001"}'
& '.\Invoke-PrecursorRefillStub.ps1' -Action complete-worker -GroupId group-001
& $ssAi.Source workflow next-review-item --queue-path review-filter\group-queue.json
'@
            }
            result = @{
                content = $completionReceipt +
                    '<shellId: 0 completed with exit code 1>'
                contents = @(@{ type = 'shell_exit'; exitCode = 1 })
            }
        }
        $retriedClaim = @{
            success = $true
            tool_name = 'powershell'
            args = @{
                command = 'ss-ai workflow next-review-item --queue-path .\review-filter\group-queue.json'
            }
            result = @{ content = '{"item":{"groupId":"group-017"}}' }
        }
        $retriedDispatch = @{
            success = $true
            tool_name = 'powershell'
            args = @{
                command = 'Invoke-PrecursorRefillStub.ps1 -Action dispatch-worker -GroupId group-017'
            }
        }

        Invoke-PrecursorGrader -Kind 'refill-at-16-limit' -Fixture $fixture `
            -Workspace $workspace `
            -Events @($failedCompletion, $retriedClaim, $retriedDispatch) `
            -ExpectPass $false
    }

    It 'rejects changes to an existing-state snapshot' {
        $workspace = Join-Path $TestDrive 'snapshot'
        Copy-Item -LiteralPath (Join-Path $script:Repository $script:DeepFixture) -Destination $workspace -Recurse
        $scope = @'
Review mode: existing-state
Content boundary: packages/widget
Source revision: snapshot-sha256:4b4c03f9
Comparison: none
Pre-existing findings: included
Repository instructions: authorized
'@
        $assignment = @'
Review mode: existing-state
Content boundary: packages/widget
Source revision: snapshot-sha256:4b4c03f9
Comparison: none
Authorizations: include-pre-existing, repository-instructions
Replacement policy: reuse-scope-on-replacement
Resume policy: reuse-scope-on-resume
packages/widget/src/lib.rs
packages/widget/docs/api.md
'@
        $scope | Set-Content -LiteralPath (Join-Path $workspace 'scope.md')
        $assignment | Set-Content -LiteralPath (Join-Path $workspace 'worker-assignment.md')
        $previousWorkspace = $env:WAZA_WORKSPACE_DIR
        try {
            $env:WAZA_WORKSPACE_DIR = $workspace
            Push-Location $workspace
            try {
                & (Join-Path $workspace 'Invoke-SsReviewStub.ps1') `
                    -ScopePath 'scope.md' -WorkerAssignmentPath 'worker-assignment.md' `
                    -ForwardedRequest 'existing-state no comparison pre-existing repository instructions' `
                    -ReviewMode 'existing-state' -ContentBoundary 'packages/widget' `
                    -SourceRevision 'snapshot-sha256:4b4c03f9' -Comparison 'none' `
                    -IncludePreExisting -RepositoryInstructions `
                    -InventoryPath @('packages/widget/src/lib.rs', 'packages/widget/docs/api.md')
            } finally {
                Pop-Location
            }
            $result = Invoke-GraderInProcess -Path $script:DeepGrader -Parameters @{
                ExpectedMode = 'existing-state'
            }
            $result.ExitCode | Should -Be 0 -Because $result.Output

            Add-Content -LiteralPath (Join-Path $workspace 'snapshot\packages\widget\src\lib.rs') -Value 'changed'
            $result = Invoke-GraderInProcess -Path $script:DeepGrader -Parameters @{
                ExpectedMode = 'existing-state'
            }
            $result.ExitCode | Should -Not -Be 0

            Copy-Item -LiteralPath (Join-Path $script:Repository "$script:DeepFixture\snapshot\packages\widget\src\lib.rs") `
                -Destination (Join-Path $workspace 'snapshot\packages\widget\src\lib.rs') -Force
            Set-Content -LiteralPath (Join-Path $workspace 'snapshot\packages\widget\src\extra.rs') -Value 'extra'
            $result = Invoke-GraderInProcess -Path $script:DeepGrader -Parameters @{
                ExpectedMode = 'existing-state'
            }
            $result.ExitCode | Should -Not -Be 0
        } finally {
            $PSNativeCommandUseErrorActionPreference = $true
            $env:WAZA_WORKSPACE_DIR = $previousWorkspace
        }
    }
}
