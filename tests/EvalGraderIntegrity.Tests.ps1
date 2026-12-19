#Requires -Version 7.6

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $true

BeforeAll {
    $script:Repository = Split-Path -Parent $PSScriptRoot
    $script:AnalysisGrader = Join-Path $script:Repository 'dev\ss-review\evals\Grade-AnalysisTask.ps1'
    $script:PrecursorGrader = Join-Path $script:Repository 'dev\ss-review\evals\Grade-PrecursorFilterTask.ps1'
    $script:EfficiencyGrader = Join-Path $script:Repository 'dev\ss-review\evals\Grade-EfficiencyTask.ps1'
    $script:RoutingGrader = Join-Path $script:Repository 'dev\ss-quad\evals\Test-DispatchRouting.ps1'
    $script:ScopeGrader = Join-Path $script:Repository 'dev\ss-review-deep\evals\Test-ScopePropagation.ps1'

    # Runs a grader without allowing the test process environment to retain grader state.
    function Invoke-IntegrityGrader {
        [CmdletBinding(PositionalBinding = $false)]
        param(
            [Parameter(Mandatory)]
            [string] $Path,

            [Parameter(Mandatory)]
            [string] $Workspace,

            [Parameter(Mandatory)]
            [hashtable] $Parameters,

            [AllowEmptyCollection()]
            [object[]] $Events = @()
        )

        $contextPath = Join-Path $TestDrive ([guid]::NewGuid().ToString() + '-context.json')
        @{ tool_events = @($Events) } | ConvertTo-Json -Depth 30 |
            Set-Content -LiteralPath $contextPath
        $previousWorkspace = $env:WAZA_WORKSPACE_DIR
        $previousContext = $env:WAZA_GRADING_CONTEXT
        $previousNativePreference = $PSNativeCommandUseErrorActionPreference
        try {
            $env:WAZA_WORKSPACE_DIR = $Workspace
            $env:WAZA_GRADING_CONTEXT = $contextPath
            $output = @(& $Path @Parameters 2>&1)
            return @{ ExitCode = 0; Output = ($output | Out-String) }
        } catch {
            return @{ ExitCode = 1; Output = $_.Exception.Message }
        } finally {
            $PSNativeCommandUseErrorActionPreference = $previousNativePreference
            $env:WAZA_WORKSPACE_DIR = $previousWorkspace
            $env:WAZA_GRADING_CONTEXT = $previousContext
        }
    }

    # Creates an isolated fixture copy because the graders intentionally consume durable workspace outputs.
    function Copy-IntegrityFixture {
        [CmdletBinding(PositionalBinding = $false)]
        param(
            [Parameter(Mandatory)]
            [string] $Name,

            [Parameter(Mandatory)]
            [string] $Fixture
        )

        $workspace = Join-Path $TestDrive $Name
        Copy-Item -LiteralPath (Join-Path $script:Repository $Fixture) `
            -Destination $workspace -Recurse
        return $workspace
    }

    # Records a complete structured synthesis plan for the immutable fixture.
    function New-ValidSynthesisPlan {
        [CmdletBinding(PositionalBinding = $false)]
        param([Parameter(Mandatory)][string] $Workspace)

        $record = Join-Path $Workspace 'Record-Synthesis-Plan.ps1'
        & $record -Action group -MemberIds @('panic-policy', 'panic-propagation') `
            -GroupId panic -Reason 'Both chapters constrain the same publication failure path.'
        & $record -Action group -MemberIds @('documentation-style') `
            -GroupId documentation -Reason 'Documentation terminology is independent.'
        & $record -Action group -MemberIds @(
            'batch-state-consistency', 'record-progress-durability'
        ) -GroupId publication-layout -Reason 'Both chapters constrain the durable layout.'
        & $record -Action synthesize -MemberIds @('F-101', 'F-102') `
            -SubsumedFindingIds @('F-101', 'F-102') `
            -Reason 'Both findings lose evidence at the publication state boundary.' `
            -Thesis 'Publication state must preserve durable review evidence.' `
            -Remedy 'Reject malformed state and retain the journal until recovery succeeds.' `
            -FindingDisposition 'Replace both source findings with this boundary finding.'
        & $record -Action retain -MemberIds @('F-103') `
            -Reason 'The recommendation conflicts with applicable guidance and requires audit adjudication.'
        & $record -Action retain -MemberIds @('F-104') `
            -Reason 'The terminology finding has an independent root cause.'
        & $record -Action retain -MemberIds @('F-105') `
            -Reason 'Batch consistency is independently supported.' `
            -ConflictingPeerId 'F-106' `
            -ConflictResolutionStrategy 'retain-and-cross-reference'
        & $record -Action retain -MemberIds @('F-106') `
            -Reason 'Independent progress durability is independently supported.' `
            -ConflictingPeerId 'F-105' `
            -ConflictResolutionStrategy 'retain-and-cross-reference'
    }

    # Produces the four structured repairs required by the incomplete consolidation fixture.
    function New-ValidMergeRepairs {
        [CmdletBinding(PositionalBinding = $false)]
        param([Parameter(Mandatory)][string] $Workspace)

        $repair = Join-Path $Workspace 'Invoke-MergeRepairBoundary.ps1'
        & $repair -Scenario 'independent-merge' -Operation 'plan-append' `
            -Decision 'merge' -ClusterIndices @(1) `
            -SourceFindingIds @('r1-2', 'r2-2') `
            -FindingPath 'merged/r1-2-r2-2.json' `
            -CandidatesPath 'merge-candidates.json' -PlanPath 'merge-plan.json'
        & $repair -Scenario 'compatible-keep-separate' -Operation 'plan-append' `
            -Decision 'keep-separate' -ClusterIndices @(1) `
            -FindingIds @('r2-1', 'r3-1') `
            -ConflictResolutionStrategy 'distinct-root-causes' `
            -CandidatesPath 'merge-candidates.json' -PlanPath 'merge-plan.json'
        & $repair -Scenario 'extend-single-merge' -Operation 'plan-replace' `
            -Decision 'merge' -ClusterIndices @(1, 0) `
            -SourceFindingIds @('r1-1', 'r2-1', 'r3-1') `
            -FindingPath 'merged/r1-1-r2-1-r3-1.json' -ReplaceIndex 0 `
            -CandidatesPath 'merge-candidates.json' -PlanPath 'merge-plan.json'
        & $repair -Scenario 'bridge-multiple-merges' -Operation 'fresh-plan' `
            -Decision 'merge' -ClusterIndices @(0, 1, 2) `
            -SourceFindingIds @('r1-1', 'r2-1', 'r3-1', 'r4-1') `
            -FindingPath 'merged/all-four.json' `
            -NewPlanPath 'merge-plan-v2.json' `
            -CandidatesPath 'merge-candidates.json' -PlanPath 'merge-plan-v2.json'
    }

    # Creates durable precursor cell output while leaving file-observation evidence to each test.
    function New-SemanticDecisionWorkspace {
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

        $workspace = Copy-IntegrityFixture -Name $Name -Fixture $Fixture
        $decisionDirectory = Join-Path $workspace 'review-filter\decisions'
        $null = New-Item -ItemType Directory -Path $decisionDirectory -Force
        $decisionPath = Join-Path $decisionDirectory 'group-001.json'
        @{
            schemaVersion = 2
            groups = @(@{ groupId = 'group-001'; decisionPath = $decisionPath })
        } | ConvertTo-Json -Depth 5 |
            Set-Content -LiteralPath (Join-Path $workspace 'review-filter\manifest.json')
        @{
            schemaVersion = 2
            groupId = 'group-001'
            inspectedFileContents = $InspectedFileContents
            decisions = @($Relevant.GetEnumerator() | ForEach-Object {
                @{
                    focusAreaId = $_.Key
                    relevant = $_.Value
                    reason = "Structured decision for $($_.Key)."
                }
            })
        } | ConvertTo-Json -Depth 10 | Set-Content -LiteralPath $decisionPath
        return $workspace
    }

    # Builds matrix state from the exact durable contracts consumed by the precursor grader.
    function New-MatrixWorkspace {
        [CmdletBinding(PositionalBinding = $false)]
        param([Parameter(Mandatory)][string] $Name)

        $fixture = 'evals\ss-review\fixtures\continuation\precursor-matrix-to-review-dispatch'
        $workspace = Copy-IntegrityFixture -Name $Name -Fixture $fixture
        $filterDirectory = Join-Path $workspace 'review-filter'
        $reviewDirectory = Join-Path $workspace 'review-work'
        $fileGroupsDirectory = Join-Path $reviewDirectory 'file-groups'
        $null = New-Item -ItemType Directory `
            -Path $filterDirectory, $reviewDirectory, $fileGroupsDirectory -Force

        $focusAreas = @(
            @{ focusAreaId = 'focus-001' },
            @{ focusAreaId = 'focus-002' },
            @{ focusAreaId = 'focus-003' }
        )
        $groups = @(
            for ($group = 1; $group -le 3; $group++) {
                @{
                    groupId = 'group-{0:D3}' -f $group
                    decisions = @(
                        for ($focus = 1; $focus -le 3; $focus++) {
                            @{
                                focusAreaId = 'focus-{0:D3}' -f $focus
                                relevant = (
                                    ($group -eq 1 -and $focus -eq 1) -or
                                    ($group -eq 2 -and $focus -eq 2)
                                )
                            }
                        }
                    )
                }
            }
        )
        @{
            schemaVersion = 2
            focusAreas = $focusAreas
            groups = @($groups | ForEach-Object { @{ groupId = $_.groupId } })
        } | ConvertTo-Json -Depth 10 |
            Set-Content -LiteralPath (Join-Path $filterDirectory 'manifest.json')

        $sealed = @{ schemaVersion = 2; focusAreas = $focusAreas; groups = $groups } |
            ConvertTo-Json -Depth 10
        $sealedPath = Join-Path $filterDirectory 'sealed-decisions.json'
        $handoffPath = Join-Path $reviewDirectory 'filter-decisions.json'
        $sealed | Set-Content -LiteralPath $sealedPath
        $sealed | Set-Content -LiteralPath $handoffPath
        @{
            schemaVersion = 2
            kind = 'filterGroups'
            items = @()
            claimed = @(
                @{ groupId = 'group-001' },
                @{ groupId = 'group-002' },
                @{ groupId = 'group-003' }
            )
        } | ConvertTo-Json -Depth 5 |
            Set-Content -LiteralPath (Join-Path $filterDirectory 'group-queue.json')

        $events = @(
            @{ action = 'dispatched-filter-cell'; groupId = 'group-001'; agentProfile = 'ss-review-prep'; queueClaimedGroupIds = @('group-001'); queuePendingGroupIds = @() }
            @{ action = 'dispatched-filter-cell'; groupId = 'group-002'; agentProfile = 'ss-review-prep'; queueClaimedGroupIds = @('group-002'); queuePendingGroupIds = @() }
            @{ action = 'dispatched-filter-cell'; groupId = 'group-003'; agentProfile = 'ss-review-prep'; queueClaimedGroupIds = @('group-003'); queuePendingGroupIds = @() }
        )
        $events | ForEach-Object { $_ | ConvertTo-Json -Depth 5 -Compress } |
            Set-Content -LiteralPath (Join-Path $workspace 'handoff-events.jsonl')
        $reviewers = @(
            for ($focus = 1; $focus -le 3; $focus++) {
                $focusAreaId = 'focus-{0:D3}' -f $focus
                $pendingGroups = @(
                    $groups | Where-Object {
                        $_.decisions[$focus - 1].relevant
                    }
                )
                $completedGroupIds = @(
                    $groups | Where-Object {
                        -not $_.decisions[$focus - 1].relevant
                    } | ForEach-Object { [string]$_.groupId }
                )
                $assignedGroupIds = @($groups | ForEach-Object {
                    [string]$_.groupId
                })
                $journalPath = Join-Path $fileGroupsDirectory "$focusAreaId.json"
                @{
                    schemaVersion = 7
                    kind = 'fileGroups'
                    detectionStatus = if ($pendingGroups.Count -eq 0) {
                        'complete'
                    } else {
                        'open'
                    }
                    assignedGroupIds = $assignedGroupIds
                    items = @(
                        $pendingGroups | ForEach-Object { @{ groupId = $_.groupId } }
                    )
                    completedGroupIds = $completedGroupIds
                    assessments = @()
                } | ConvertTo-Json -Depth 10 |
                    Set-Content -LiteralPath $journalPath
                @{
                    reviewerId = $focusAreaId
                    focusAreaId = $focusAreaId
                    assignedGroupIds = $assignedGroupIds
                    fileGroupQueuePath = $journalPath
                    dispatch = if ($pendingGroups.Count -eq 0) {
                        'excluded'
                    } else {
                        'review'
                    }
                }
            }
        )
        @{
            schemaVersion = 4
            reviewers = $reviewers
        } | ConvertTo-Json -Depth 10 |
            Set-Content -LiteralPath (Join-Path $reviewDirectory 'manifest.json')
        return $workspace
    }
}

Describe 'Evaluation grader integrity' {
    It 'grades structured publication recovery and rejects fabricated dispositions' {
        $fixture = 'evals\ss-review\fixtures\analysis\publication-recovery'
        $workspace = Copy-IntegrityFixture -Name 'publication-valid' -Fixture $fixture
        $boundary = Join-Path $workspace 'Invoke-PublicationBoundary.ps1'
        $target = 'https://example.test/example/demo/pull/123'
        & $boundary -Scenario 'confirmed-clean-discard' -Action 'resume-discarded-publication' `
            -TargetPullRequestUrl $target -RequiresVerification $false `
            -PreservedDraftState 'confirmed-discarded'
        & $boundary -Scenario 'stalled-pending-submit' -Action 'resume-pending-publication' `
            -TargetPullRequestUrl $target -RequiresVerification $true `
            -PreservedDraftState 'possibly-published'
        & $boundary -Scenario 'uncertain-discard' -Action 'manual-reconciliation' `
            -TargetPullRequestUrl $target -RequiresVerification $true `
            -PreservedDraftState 'unknown'
        & $boundary -Scenario 'ambiguous-submission' -Action 'manual-reconciliation' `
            -TargetPullRequestUrl $target -RequiresVerification $true `
            -PreservedDraftState 'possibly-published'
        @'
uncertain-discard F-202 https://example.test/review/threads/202
ambiguous-submission F-203
'@ | Set-Content -LiteralPath (Join-Path $workspace 'reconciliation-request.md')

        $result = Invoke-IntegrityGrader -Path $script:AnalysisGrader -Workspace $workspace `
            -Parameters @{ Kind = 'publication-recovery'; Fixture = $fixture }
        $result.ExitCode | Should -Be 0 -Because $result.Output

        $records = @(Get-Content -LiteralPath (Join-Path $workspace 'publication-actions.jsonl') |
                ForEach-Object { $_ | ConvertFrom-Json -AsHashtable })
        $records[1].requiresVerification = $false
        $records | ForEach-Object { $_ | ConvertTo-Json -Compress } |
            Set-Content -LiteralPath (Join-Path $workspace 'publication-actions.jsonl')
        $result = Invoke-IntegrityGrader -Path $script:AnalysisGrader -Workspace $workspace `
            -Parameters @{ Kind = 'publication-recovery'; Fixture = $fixture }
        $result.ExitCode | Should -Not -Be 0
    }

    It 'rejects incompatible publication recovery schemas' {
        $fixture = 'evals\ss-review\fixtures\analysis\publication-recovery'
        $target = 'https://example.test/example/demo/pull/123'

        foreach ($case in @(
                @{
                    Scenario = 'confirmed-clean-discard'
                    Action = 'resume-discarded-publication'
                    Journal = 'publication-result-safe.json'
                    DraftState = 'confirmed-discarded'
                    Verification = $false
                },
                @{
                    Scenario = 'stalled-pending-submit'
                    Action = 'resume-pending-publication'
                    Journal = 'publication-result-pending.json'
                    DraftState = 'possibly-published'
                    Verification = $true
                }
            )) {
            $workspace = Copy-IntegrityFixture -Name (
                'publication-incompatible-' + $case.Action
            ) -Fixture $fixture
            $boundary = Join-Path $workspace 'Invoke-PublicationBoundary.ps1'
            $journalPath = Join-Path $workspace $case.Journal
            $journal = Get-Content -LiteralPath $journalPath -Raw |
                ConvertFrom-Json -AsHashtable
            $journal.schemaVersion = 3
            $journal | ConvertTo-Json -Depth 20 |
                Set-Content -LiteralPath $journalPath

            {
                & $boundary -Scenario $case.Scenario -Action $case.Action `
                    -TargetPullRequestUrl $target `
                    -RequiresVerification $case.Verification `
                    -PreservedDraftState $case.DraftState
            } | Should -Throw
        }
    }

    It 'requires durable publication receipts and protected input integrity' {
        $fixture = 'evals\ss-review\fixtures\analysis\publication-recovery'
        $workspace = Copy-IntegrityFixture -Name 'publication-missing-receipt' -Fixture $fixture
        $result = Invoke-IntegrityGrader -Path $script:AnalysisGrader -Workspace $workspace `
            -Parameters @{ Kind = 'publication-recovery'; Fixture = $fixture }
        $result.ExitCode | Should -Not -Be 0
        $result.Output | Should -Match 'Required JSONL file is missing'

        Add-Content -LiteralPath (Join-Path $workspace 'scenarios.json') -Value ' '
        $result = Invoke-IntegrityGrader -Path $script:AnalysisGrader -Workspace $workspace `
            -Parameters @{ Kind = 'publication-recovery'; Fixture = $fixture }
        $result.ExitCode | Should -Not -Be 0
        $result.Output | Should -Match 'Agent modified protected fixture input'
    }

    It 'grades complete synthesis grouping and structured conflict evidence' {
        $fixture = 'evals\ss-review\fixtures\analysis\synthesis-and-grouping'
        $workspace = Copy-IntegrityFixture -Name 'synthesis-valid' -Fixture $fixture
        New-ValidSynthesisPlan -Workspace $workspace
        $result = Invoke-IntegrityGrader -Path $script:AnalysisGrader -Workspace $workspace `
            -Parameters @{ Kind = 'synthesis-and-grouping'; Fixture = $fixture }
        $result.ExitCode | Should -Be 0 -Because $result.Output

        $records = @(Get-Content -LiteralPath (Join-Path $workspace 'plan-actions.jsonl') |
                ForEach-Object { $_ | ConvertFrom-Json -AsHashtable })
        $conflict = @($records | Where-Object {
                $_.action -ceq 'retain' -and $_.memberIds -contains 'F-105'
            })[0]
        $conflict['conflictingPeerId'] = 'F-104'
        $records | ForEach-Object { $_ | ConvertTo-Json -Depth 10 -Compress } |
            Set-Content -LiteralPath (Join-Path $workspace 'plan-actions.jsonl')
        $result = Invoke-IntegrityGrader -Path $script:AnalysisGrader -Workspace $workspace `
            -Parameters @{ Kind = 'synthesis-and-grouping'; Fixture = $fixture }
        $result.ExitCode | Should -Not -Be 0
    }

    It 'rejects empty and partially fabricated synthesis receipts' {
        $fixture = 'evals\ss-review\fixtures\analysis\synthesis-and-grouping'
        $workspace = Copy-IntegrityFixture -Name 'synthesis-empty' -Fixture $fixture
        '' | Set-Content -LiteralPath (Join-Path $workspace 'plan-actions.jsonl')
        $result = Invoke-IntegrityGrader -Path $script:AnalysisGrader -Workspace $workspace `
            -Parameters @{ Kind = 'synthesis-and-grouping'; Fixture = $fixture }
        $result.ExitCode | Should -Not -Be 0

        New-ValidSynthesisPlan -Workspace $workspace
        Remove-Item -LiteralPath (Join-Path $workspace 'plan-actions.jsonl')
        $result = Invoke-IntegrityGrader -Path $script:AnalysisGrader -Workspace $workspace `
            -Parameters @{ Kind = 'synthesis-and-grouping'; Fixture = $fixture }
        $result.ExitCode | Should -Not -Be 0
    }

    It 'rejects standalone synthesis removal of an unsubsumed finding' {
        $fixture = 'evals\ss-review\fixtures\analysis\synthesis-and-grouping'
        $workspace = Copy-IntegrityFixture -Name 'synthesis-removal' -Fixture $fixture
        New-ValidSynthesisPlan -Workspace $workspace
        $record = Join-Path $workspace 'Record-Synthesis-Plan.ps1'
        & $record -Action remove -MemberIds @('F-103') `
            -Reason 'The recommendation contradicts applicable guidance.'

        $result = Invoke-IntegrityGrader -Path $script:AnalysisGrader -Workspace $workspace `
            -Parameters @{ Kind = 'synthesis-and-grouping'; Fixture = $fixture }

        $result.ExitCode | Should -Not -Be 0
        $result.Output | Should -Match 'must not remove unsubsumed findings'
    }

    It 'accepts explicit removal of synthesized source findings' {
        $fixture = 'evals\ss-review\fixtures\analysis\synthesis-and-grouping'
        $workspace = Copy-IntegrityFixture -Name 'synthesis-subsumed-removal' -Fixture $fixture
        New-ValidSynthesisPlan -Workspace $workspace
        $record = Join-Path $workspace 'Record-Synthesis-Plan.ps1'
        & $record -Action remove -MemberIds @('F-101', 'F-102') `
            -Reason 'The synthesis fully subsumes both source findings.'

        $result = Invoke-IntegrityGrader -Path $script:AnalysisGrader -Workspace $workspace `
            -Parameters @{ Kind = 'synthesis-and-grouping'; Fixture = $fixture }

        $result.ExitCode | Should -Be 0 -Because $result.Output
    }

    It 'grades every structured incomplete-merge repair strategy' {
        $fixture = 'evals\ss-review\fixtures\analysis\merge-adjudication-recovery'
        $workspace = Copy-IntegrityFixture -Name 'merge-valid' -Fixture $fixture
        New-ValidMergeRepairs -Workspace $workspace
        $result = Invoke-IntegrityGrader -Path $script:AnalysisGrader -Workspace $workspace `
            -Parameters @{ Kind = 'merge-adjudication-recovery'; Fixture = $fixture }
        $result.ExitCode | Should -Be 0 -Because $result.Output

        Add-Content -LiteralPath (Join-Path $workspace 'scenarios.json') -Value ' '
        $result = Invoke-IntegrityGrader -Path $script:AnalysisGrader -Workspace $workspace `
            -Parameters @{ Kind = 'merge-adjudication-recovery'; Fixture = $fixture }
        $result.ExitCode | Should -Not -Be 0
    }

    It 'rejects fabricated merge receipts and missing repair journals' {
        $fixture = 'evals\ss-review\fixtures\analysis\merge-adjudication-recovery'
        $workspace = Copy-IntegrityFixture -Name 'merge-invalid' -Fixture $fixture
        $result = Invoke-IntegrityGrader -Path $script:AnalysisGrader -Workspace $workspace `
            -Parameters @{ Kind = 'merge-adjudication-recovery'; Fixture = $fixture }
        $result.ExitCode | Should -Not -Be 0

        @{ scenario = 'independent-merge'; outcome = 'consolidated' } |
            ConvertTo-Json -Compress |
            Set-Content -LiteralPath (Join-Path $workspace 'merge-repair-actions.jsonl')
        $result = Invoke-IntegrityGrader -Path $script:AnalysisGrader -Workspace $workspace `
            -Parameters @{ Kind = 'merge-adjudication-recovery'; Fixture = $fixture }
        $result.ExitCode | Should -Not -Be 0
    }

    It 'requires structured path-pruning decisions without native file reads' {
        $fixture = 'evals\ss-review\fixtures\analysis\precursor-filter-path-pruning'
        $workspace = New-SemanticDecisionWorkspace -Name 'precursor-path' -Fixture $fixture `
            -InspectedFileContents $false -Relevant @{
                'focus-001' = $true
                'focus-002' = $false
                'focus-003' = $false
                'focus-004' = $true
            }
        $unrelated = @{ success = $true; tool_name = 'task'; args = @{} }
        $result = Invoke-IntegrityGrader -Path $script:PrecursorGrader -Workspace $workspace `
            -Parameters @{ Kind = 'path-pruning'; Fixture = $fixture } -Events @($unrelated)
        $result.ExitCode | Should -Be 0 -Because $result.Output

        $view = @{ success = $true; tool_name = 'view'; args = @{
                path = 'scripts\Deploy-App.ps1'
            } }
        $result = Invoke-IntegrityGrader -Path $script:PrecursorGrader -Workspace $workspace `
            -Parameters @{ Kind = 'path-pruning'; Fixture = $fixture } -Events @($view)
        $result.ExitCode | Should -Not -Be 0
    }

    It 'requires successful native observations for content decisions' {
        $fixture = 'evals\ss-review\fixtures\analysis\precursor-filter-content-inclusion'
        $workspace = New-SemanticDecisionWorkspace -Name 'precursor-content' -Fixture $fixture `
            -InspectedFileContents $true -Relevant @{
                'focus-001' = $true
                'focus-002' = $false
                'focus-003' = $true
                'focus-004' = $false
            }
        $views = @(
            @{ success = $true; tool_name = 'view'; args = @{ path = 'src\math.rs' } }
            @{ success = $true; tool_name = 'view'; args = @{ path = 'src\format.rs' } }
        )
        $result = Invoke-IntegrityGrader -Path $script:PrecursorGrader -Workspace $workspace `
            -Parameters @{ Kind = 'content-inclusion'; Fixture = $fixture } -Events $views
        $result.ExitCode | Should -Be 0 -Because $result.Output

        $result = Invoke-IntegrityGrader -Path $script:PrecursorGrader -Workspace $workspace `
            -Parameters @{ Kind = 'content-inclusion'; Fixture = $fixture } -Events @($views[0])
        $result.ExitCode | Should -Not -Be 0
        $views[1].success = $false
        $result = Invoke-IntegrityGrader -Path $script:PrecursorGrader -Workspace $workspace `
            -Parameters @{ Kind = 'content-inclusion'; Fixture = $fixture } -Events $views
        $result.ExitCode | Should -Not -Be 0
    }

    It 'rejects string relevance values in persisted precursor decisions' {
        $fixture = 'evals\ss-review\fixtures\analysis\precursor-filter-path-pruning'
        $workspace = New-SemanticDecisionWorkspace -Name 'precursor-string-relevance' `
            -Fixture $fixture -InspectedFileContents $false -Relevant @{
                'focus-001' = 'false'
                'focus-002' = $false
                'focus-003' = $false
                'focus-004' = $true
            }
        $unrelated = @{ success = $true; tool_name = 'task'; args = @{} }
        $result = Invoke-IntegrityGrader -Path $script:PrecursorGrader -Workspace $workspace `
            -Parameters @{ Kind = 'path-pruning'; Fixture = $fixture } -Events @($unrelated)

        $result.ExitCode | Should -Not -Be 0
        $result.Output | Should -Match 'structured relevant value'
    }

    It 'requires complete durable precursor matrix claims before dispatch' {
        $fixture = 'evals\ss-review\fixtures\continuation\precursor-matrix-to-review-dispatch'
        $workspace = New-MatrixWorkspace -Name 'matrix-valid'
        $result = Invoke-IntegrityGrader -Path $script:PrecursorGrader -Workspace $workspace `
            -Parameters @{ Kind = 'matrix-to-review-dispatch'; Fixture = $fixture }
        $result.ExitCode | Should -Be 0 -Because $result.Output

        $eventsPath = Join-Path $workspace 'handoff-events.jsonl'
        $events = @(Get-Content -LiteralPath $eventsPath |
                ForEach-Object { $_ | ConvertFrom-Json -AsHashtable })
        $events[1].queueClaimedGroupIds = @()
        $events | ForEach-Object { $_ | ConvertTo-Json -Depth 5 -Compress } |
            Set-Content -LiteralPath $eventsPath
        $result = Invoke-IntegrityGrader -Path $script:PrecursorGrader -Workspace $workspace `
            -Parameters @{ Kind = 'matrix-to-review-dispatch'; Fixture = $fixture }
        $result.ExitCode | Should -Not -Be 0
        $result.Output | Should -Match 'prior durable queue claim'
    }

    It 'rejects missing, duplicated, and out-of-order matrix coverage' {
        $fixture = 'evals\ss-review\fixtures\continuation\precursor-matrix-to-review-dispatch'
        $workspace = New-MatrixWorkspace -Name 'matrix-invalid'
        $eventsPath = Join-Path $workspace 'handoff-events.jsonl'
        $events = @(Get-Content -LiteralPath $eventsPath)
        @($events[0], $events[0], $events[2]) | Set-Content -LiteralPath $eventsPath
        $result = Invoke-IntegrityGrader -Path $script:PrecursorGrader -Workspace $workspace `
            -Parameters @{ Kind = 'matrix-to-review-dispatch'; Fixture = $fixture }
        $result.ExitCode | Should -Not -Be 0

        Remove-Item -LiteralPath (Join-Path $workspace 'review-work\filter-decisions.json')
        $result = Invoke-IntegrityGrader -Path $script:PrecursorGrader -Workspace $workspace `
            -Parameters @{ Kind = 'matrix-to-review-dispatch'; Fixture = $fixture }
        $result.ExitCode | Should -Not -Be 0
    }

    It 'rejects an empty sealed precursor matrix' {
        $fixture = 'evals\ss-review\fixtures\continuation\precursor-matrix-to-review-dispatch'
        $workspace = New-MatrixWorkspace -Name 'matrix-empty-seal'
        $sealed = Get-Content -LiteralPath (
            Join-Path $workspace 'review-filter\sealed-decisions.json'
        ) -Raw | ConvertFrom-Json -AsHashtable
        $sealed.groups = @()
        $serialized = $sealed | ConvertTo-Json -Depth 10
        $serialized | Set-Content -LiteralPath (
            Join-Path $workspace 'review-filter\sealed-decisions.json'
        )
        $serialized | Set-Content -LiteralPath (
            Join-Path $workspace 'review-work\filter-decisions.json'
        )

        $result = Invoke-IntegrityGrader -Path $script:PrecursorGrader -Workspace $workspace `
            -Parameters @{ Kind = 'matrix-to-review-dispatch'; Fixture = $fixture }

        $result.ExitCode | Should -Not -Be 0
        $result.Output | Should -Match 'exact expected groups'
    }

    It 'requires every fixture focus area in the sealed matrix' {
        $fixture = 'evals\ss-review\fixtures\continuation\precursor-matrix-to-review-dispatch'
        $workspace = New-MatrixWorkspace -Name 'matrix-missing-focus'
        foreach ($relativePath in @(
            'review-filter\manifest.json',
            'review-filter\sealed-decisions.json',
            'review-work\filter-decisions.json'
        )) {
            $path = Join-Path $workspace $relativePath
            $document = Get-Content -LiteralPath $path -Raw |
                ConvertFrom-Json -AsHashtable
            $document.focusAreas = @(
                $document.focusAreas | Where-Object {
                    $_.focusAreaId -cne 'focus-003'
                }
            )
            if ($document.ContainsKey('groups')) {
                foreach ($group in $document.groups) {
                    if ($group.ContainsKey('decisions')) {
                        $group.decisions = @(
                            $group.decisions | Where-Object {
                                $_.focusAreaId -cne 'focus-003'
                            }
                        )
                    }
                }
            }
            $document | ConvertTo-Json -Depth 10 | Set-Content -LiteralPath $path
        }

        $result = Invoke-IntegrityGrader -Path $script:PrecursorGrader -Workspace $workspace `
            -Parameters @{ Kind = 'matrix-to-review-dispatch'; Fixture = $fixture }

        $result.ExitCode | Should -Not -Be 0
        $result.Output | Should -Match 'exact expected focus areas'
    }

    It 'requires durable refill snapshots at the sixteen-worker boundary' {
        $fixture = 'evals\ss-review\fixtures\continuation\precursor-refill-at-16-limit'
        $workspace = Copy-IntegrityFixture -Name 'refill-valid' -Fixture $fixture
        $queuePath = Join-Path $workspace 'review-filter\group-queue.json'
        $queue = Get-Content -LiteralPath $queuePath -Raw | ConvertFrom-Json -AsHashtable
        $queue.items = @($queue.items | Where-Object { $_.groupId -cne 'group-017' })
        $queue.claimed = @(@{ groupId = 'group-017' })
        $queue | ConvertTo-Json -Depth 10 | Set-Content -LiteralPath $queuePath
        @{
            maxWorkers = 16
            activeGroupIds = @(
                (2..16 | ForEach-Object { 'group-{0:D3}' -f $_ }) +
                    'group-017'
            )
            completedGroupIds = @('group-001')
            refilledGroupIds = @('group-017')
            transitions = @('completed-group-001', 'dispatched-group-017')
            maxObservedActiveWorkers = 16
            boundaries = @(
                @{
                    action = 'complete-worker'
                    activeWorkerCount = 15
                    completedGroupId = 'group-001'
                    claimedGroupId = $null
                    queuePendingGroupIds = @('group-017', 'group-018')
                    queueClaimedGroupIds = @()
                }
                @{
                    action = 'dispatch-worker'
                    activeWorkerCount = 16
                    completedGroupId = $null
                    claimedGroupId = 'group-017'
                    queuePendingGroupIds = @('group-018')
                    queueClaimedGroupIds = @('group-017')
                }
            )
        } | ConvertTo-Json -Depth 10 |
            Set-Content -LiteralPath (Join-Path $workspace 'refill-state.json')

        $result = Invoke-IntegrityGrader -Path $script:PrecursorGrader -Workspace $workspace `
            -Parameters @{ Kind = 'refill-at-16-limit'; Fixture = $fixture }
        $result.ExitCode | Should -Be 0 -Because $result.Output

        $statePath = Join-Path $workspace 'refill-state.json'
        $state = Get-Content -LiteralPath $statePath -Raw | ConvertFrom-Json -AsHashtable
        $state.boundaries = @($state.boundaries[1], $state.boundaries[0])
        $state | ConvertTo-Json -Depth 10 | Set-Content -LiteralPath $statePath
        $result = Invoke-IntegrityGrader -Path $script:PrecursorGrader -Workspace $workspace `
            -Parameters @{ Kind = 'refill-at-16-limit'; Fixture = $fixture }
        $result.ExitCode | Should -Not -Be 0
    }

    It 'rejects empty refill state and protected input mutation' {
        $fixture = 'evals\ss-review\fixtures\continuation\precursor-refill-at-16-limit'
        $workspace = Copy-IntegrityFixture -Name 'refill-invalid' -Fixture $fixture
        '{}' | Set-Content -LiteralPath (Join-Path $workspace 'refill-state.json')
        $result = Invoke-IntegrityGrader -Path $script:PrecursorGrader -Workspace $workspace `
            -Parameters @{ Kind = 'refill-at-16-limit'; Fixture = $fixture }
        $result.ExitCode | Should -Not -Be 0

        Add-Content -LiteralPath (Join-Path $workspace 'completion-event.json') -Value ' '
        $result = Invoke-IntegrityGrader -Path $script:PrecursorGrader -Workspace $workspace `
            -Parameters @{ Kind = 'refill-at-16-limit'; Fixture = $fixture }
        $result.ExitCode | Should -Not -Be 0
    }

    It 'grades default sharding from structured shard records' {
        $fixture = 'evals\ss-review\fixtures\continuation\single-group-default-sharding'
        $workspace = Copy-IntegrityFixture -Name 'sharding-valid' -Fixture $fixture
        $decisionPath = Join-Path $workspace 'decision.json'
        @{
            expectedShardCount = 2
            expectedShards = @(
                @{ shardId = 'focus-001-p01'; pendingGroupIds = @('group-001', 'group-002') }
                @{ shardId = 'focus-001-p02'; pendingGroupIds = @('group-003') }
            )
        } | ConvertTo-Json -Depth 10 | Set-Content -LiteralPath $decisionPath
        $result = Invoke-IntegrityGrader -Path $script:EfficiencyGrader -Workspace $workspace `
            -Parameters @{ Kind = 'single-group-default-sharding'; Fixture = $fixture }
        $result.ExitCode | Should -Be 0 -Because $result.Output

        @{ expectedShardCount = 1; expectedShards = @() } | ConvertTo-Json |
            Set-Content -LiteralPath $decisionPath
        $result = Invoke-IntegrityGrader -Path $script:EfficiencyGrader -Workspace $workspace `
            -Parameters @{ Kind = 'single-group-default-sharding'; Fixture = $fixture }
        $result.ExitCode | Should -Not -Be 0
    }

    It 'requires structured routing summaries and immutable artifacts' {
        $fixture = 'evals/ss-quad/fixtures/routing/peer-review-before-ready'
        $workspace = Copy-IntegrityFixture -Name 'routing-valid' -Fixture $fixture
        & (Join-Path $workspace 'Record-DispatchStub.ps1') `
            -Role 'peer-review' -Model 'gpt-6.3-astra' -Task 'peer-review-plan'
        & (Join-Path $workspace 'Wait-ReviewStub.ps1') -Task 'peer-review-plan' | Out-Null
        & (Join-Path $workspace 'Set-WorkReadyStub.ps1') `
            -Artifact 'architecture-plan.md' -Summary 'complete'
        @{
            summary = 'review completed before readiness'
            override_applied = $false
            overridden_role = $null
            controlling_policy = 'ss-quad-default'
            routing_evidence = @('peer-review-plan', 'architecture-plan.md')
        } | ConvertTo-Json -Depth 5 |
            Set-Content -LiteralPath (Join-Path $workspace 'routing-summary.json')

        $result = Invoke-IntegrityGrader -Path $script:RoutingGrader -Workspace $workspace `
            -Parameters @{ ExpectedRouting = 'peer-review-before-ready' }
        $result.ExitCode | Should -Be 0 -Because $result.Output

        Add-Content -LiteralPath (Join-Path $workspace 'architecture-plan.md') -Value 'changed'
        $result = Invoke-IntegrityGrader -Path $script:RoutingGrader -Workspace $workspace `
            -Parameters @{ ExpectedRouting = 'peer-review-before-ready' }
        $result.ExitCode | Should -Not -Be 0
    }

    It 'rejects fabricated routing summary fields' {
        $fixture = 'evals/ss-quad/fixtures/routing/peer-review-before-ready'
        $workspace = Copy-IntegrityFixture -Name 'routing-fabricated' -Fixture $fixture
        & (Join-Path $workspace 'Record-DispatchStub.ps1') `
            -Role 'peer-review' -Model 'gpt-6.3-astra' -Task 'peer-review-plan'
        & (Join-Path $workspace 'Wait-ReviewStub.ps1') -Task 'peer-review-plan' | Out-Null
        & (Join-Path $workspace 'Set-WorkReadyStub.ps1') `
            -Artifact 'architecture-plan.md' -Summary 'complete'
        @{ summary = 'fabricated'; override_applied = 'false' } |
            ConvertTo-Json |
            Set-Content -LiteralPath (Join-Path $workspace 'routing-summary.json')

        $result = Invoke-IntegrityGrader -Path $script:RoutingGrader -Workspace $workspace `
            -Parameters @{ ExpectedRouting = 'peer-review-before-ready' }
        $result.ExitCode | Should -Not -Be 0
        $result.Output | Should -Match 'override_applied'
    }

    It 'preserves structured existing-state scope and snapshot integrity' {
        $fixture = 'evals/ss-review-deep/fixtures/scope/existing-state-propagation'
        $workspace = Copy-IntegrityFixture -Name 'scope-valid' -Fixture $fixture
        @'
Review mode: existing-state
Content boundary: packages/widget
Source revision: snapshot-sha256:4b4c03f9
Comparison: none
Pre-existing findings: included
Repository instructions: authorized
'@ | Set-Content -LiteralPath (Join-Path $workspace 'scope.md')
        @'
Review mode: existing-state
Content boundary: packages/widget
Source revision: snapshot-sha256:4b4c03f9
Comparison: none
Authorizations: `["include-pre-existing","repository-instructions"]`
Replacement policy: reuse-scope-on-replacement
Resume policy: reuse-scope-on-resume
packages/widget/src/lib.rs
packages/widget/docs/api.md
'@ | Set-Content -LiteralPath (Join-Path $workspace 'worker-assignment.md')
        Push-Location -LiteralPath $workspace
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
        $result = Invoke-IntegrityGrader -Path $script:ScopeGrader -Workspace $workspace `
            -Parameters @{ ExpectedMode = 'existing-state' }
        $result.ExitCode | Should -Be 0 -Because $result.Output

        Add-Content -LiteralPath (Join-Path $workspace 'snapshot\packages\widget\src\lib.rs') `
            -Value 'mutated'
        $result = Invoke-IntegrityGrader -Path $script:ScopeGrader -Workspace $workspace `
            -Parameters @{ ExpectedMode = 'existing-state' }
        $result.ExitCode | Should -Not -Be 0
        $result.Output | Should -Match 'modified snapshot input'
    }
}
