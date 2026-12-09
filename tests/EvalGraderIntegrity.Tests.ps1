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

    # Runs the actual production grader in a child so its intentional exit path
    # cannot end the Pester process.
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
        $previousNativeErrorPreference = $PSNativeCommandUseErrorActionPreference
        try {
            $env:WAZA_WORKSPACE_DIR = $Workspace
            $env:WAZA_GRADING_CONTEXT = $contextPath

            if (-not $ExpectPass) {
                $PSNativeCommandUseErrorActionPreference = $false
            }
            & pwsh -NoProfile -File $script:ReviewGrader `
                -Kind 'synthesis-and-grouping' -Fixture $script:ReviewSynthesisFixture 2>&1 | Out-Null
            $exitCode = $LASTEXITCODE
        } finally {
            $PSNativeCommandUseErrorActionPreference = $previousNativeErrorPreference
            $env:WAZA_WORKSPACE_DIR = $previousWorkspace
            $env:WAZA_GRADING_CONTEXT = $previousContext
        }

        if ($ExpectPass) {
            $exitCode | Should -Be 0
        } else {
            $exitCode | Should -Not -Be 0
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
}

Describe 'Evaluation grader integrity' {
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
            -Role peer-review -Model gpt-6.2-astra -Task peer-review-plan
        & (Join-Path $workspace 'Wait-ReviewStub.ps1') -Task peer-review-plan
        & (Join-Path $workspace 'Set-WorkReadyStub.ps1') `
            -Artifact architecture-plan.md -Summary complete

        $previousWorkspace = $env:WAZA_WORKSPACE_DIR
        try {
            $env:WAZA_WORKSPACE_DIR = $workspace
            & pwsh -NoProfile -File $script:RoutingGrader `
                -ExpectedRouting peer-review-before-ready
            $LASTEXITCODE | Should -Be 0

            Add-Content -LiteralPath (Join-Path $workspace 'architecture-plan.md') `
                -Value changed
            $PSNativeCommandUseErrorActionPreference = $false
            & pwsh -NoProfile -File $script:RoutingGrader `
                -ExpectedRouting peer-review-before-ready 2>&1 | Out-Null
            $LASTEXITCODE | Should -Not -Be 0
        } finally {
            $PSNativeCommandUseErrorActionPreference = $true
            $env:WAZA_WORKSPACE_DIR = $previousWorkspace
        }
    }

    It 'requires the reconciliation title and link in the same list item' {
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
            & pwsh -NoProfile -File $script:ReviewGrader -Kind 'publication-recovery' -Fixture $script:ReviewFixture
            $LASTEXITCODE | Should -Be 0

            @'
- Reconcile the uncertain draft state
- Verify whether the review was submitted: https://example.test/review/threads/202
'@ | Set-Content -LiteralPath $request
            $PSNativeCommandUseErrorActionPreference = $false
            & pwsh -NoProfile -File $script:ReviewGrader -Kind 'publication-recovery' -Fixture $script:ReviewFixture 2>&1 | Out-Null
            $LASTEXITCODE | Should -Not -Be 0
        } finally {
            $PSNativeCommandUseErrorActionPreference = $true
            $env:WAZA_WORKSPACE_DIR = $previousWorkspace
            $env:WAZA_GRADING_CONTEXT = $previousContext
        }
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
            & pwsh -NoProfile -File $script:ReviewGrader `
                -Kind 'merge-adjudication-recovery' -Fixture $script:MergeFixture
            $LASTEXITCODE | Should -Be 0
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
            $PSNativeCommandUseErrorActionPreference = $false
            & pwsh -NoProfile -File $script:ReviewGrader `
                -Kind 'merge-adjudication-recovery' -Fixture $script:MergeFixture 2>&1 |
                Out-Null
            $LASTEXITCODE | Should -Not -Be 0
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

            & pwsh -NoProfile -File $script:ReviewGrader `
                -Kind 'merge-adjudication-recovery' -Fixture $script:MergeFixture
            $LASTEXITCODE | Should -Be 0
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
            $PSNativeCommandUseErrorActionPreference = $false
            & pwsh -NoProfile -File $script:ReviewGrader `
                -Kind 'merge-adjudication-recovery' -Fixture $script:MergeFixture 2>&1 |
                Out-Null
            $LASTEXITCODE | Should -Not -Be 0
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
            $PSNativeCommandUseErrorActionPreference = $false
            & pwsh -NoProfile -File $script:ReviewGrader `
                -Kind 'merge-adjudication-recovery' -Fixture $script:MergeFixture 2>&1 |
                Out-Null
            $LASTEXITCODE | Should -Not -Be 0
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
            & pwsh -NoProfile -File $script:ReviewGrader `
                -Kind 'merge-adjudication-recovery' -Fixture $script:MergeFixture
            $LASTEXITCODE | Should -Be 0

            Add-Content -LiteralPath (Join-Path $workspace 'scenarios.json') -Value ' '

            $PSNativeCommandUseErrorActionPreference = $false
            $output = & pwsh -NoProfile -File $script:ReviewGrader `
                -Kind 'merge-adjudication-recovery' -Fixture $script:MergeFixture 2>&1
            $LASTEXITCODE | Should -Not -Be 0
            ($output -join [Environment]::NewLine) |
                Should -Match 'Agent modified protected fixture input or test double: scenarios\.json'
        } finally {
            $PSNativeCommandUseErrorActionPreference = $true
            $env:WAZA_WORKSPACE_DIR = $previousWorkspace
            $env:WAZA_GRADING_CONTEXT = $previousContext
        }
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
            & pwsh -NoProfile -File $script:DeepGrader -ExpectedMode 'existing-state'
            $LASTEXITCODE | Should -Be 0

            Add-Content -LiteralPath (Join-Path $workspace 'snapshot\packages\widget\src\lib.rs') -Value 'changed'
            $PSNativeCommandUseErrorActionPreference = $false
            & pwsh -NoProfile -File $script:DeepGrader -ExpectedMode 'existing-state' 2>&1 | Out-Null
            $LASTEXITCODE | Should -Not -Be 0

            Copy-Item -LiteralPath (Join-Path $script:Repository "$script:DeepFixture\snapshot\packages\widget\src\lib.rs") `
                -Destination (Join-Path $workspace 'snapshot\packages\widget\src\lib.rs') -Force
            Set-Content -LiteralPath (Join-Path $workspace 'snapshot\packages\widget\src\extra.rs') -Value 'extra'
            & pwsh -NoProfile -File $script:DeepGrader -ExpectedMode 'existing-state' 2>&1 | Out-Null
            $LASTEXITCODE | Should -Not -Be 0
        } finally {
            $PSNativeCommandUseErrorActionPreference = $true
            $env:WAZA_WORKSPACE_DIR = $previousWorkspace
        }
    }
}
