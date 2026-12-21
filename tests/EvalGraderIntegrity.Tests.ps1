#Requires -Version 7.6

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $true

BeforeAll {
    $script:Repository = Split-Path -Parent $PSScriptRoot
    $script:AnalysisGrader = Join-Path $script:Repository 'dev\ss-review\evals\Grade-AnalysisTask.ps1'
    $script:PrecursorGrader = Join-Path $script:Repository 'dev\ss-review\evals\Grade-PrecursorFilterTask.ps1'
    $script:SelfReviewGrader = Join-Path $script:Repository 'dev\ss-review\evals\Grade-SelfReviewDeliveryTask.ps1'
    $script:WarmCacheGrader = Join-Path $script:Repository 'dev\ss-autoreapprove\evals\Grade-WarmFocusAreaCacheTask.ps1'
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

    # Produces delivery artifacts through the same native renderer contract used by the eval.
    function New-SelfReviewDeliveryArtifacts {
        [CmdletBinding(PositionalBinding = $false)]
        param([Parameter(Mandatory)][string] $Workspace)

        $utility = (Get-Command ss-ai -CommandType Application -ErrorAction Stop |
            Select-Object -First 1).Source
        $rendered = Join-Path $Workspace 'rendered'
        $combinedPath = Join-Path $Workspace 'self-review-findings.md'
        $output = @(& $utility workflow prepare-markdown `
            --path (Join-Path $Workspace 'findings.json') `
            --policy-decisions-path (Join-Path $Workspace 'audit-decisions.json') `
            --output-directory $rendered `
            --destination tracker `
            --combined-path $combinedPath) | ConvertFrom-Json -AsHashtable
        return @{
            combinedPath = $combinedPath
            findings = @($output.findings)
        }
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
        $outputDirectory = Join-Path $workspace 'review-filter\outputs\group-001'
        $null = New-Item -ItemType Directory -Path $outputDirectory -Force
        $decisionPath = Join-Path $outputDirectory 'attempt-1.json'
        @{
            schemaVersion = 3
            groups = @(@{
                groupId = 'group-001'
                outputDirectory = $outputDirectory
            })
        } | ConvertTo-Json -Depth 5 |
            Set-Content -LiteralPath (Join-Path $workspace 'review-filter\manifest.json')
        @{
            schemaVersion = 3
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
        $inputsDirectory = Join-Path $reviewDirectory 'inputs'
        $outputsDirectory = Join-Path $reviewDirectory 'outputs'
        $null = New-Item -ItemType Directory `
            -Path $filterDirectory, $reviewDirectory, $inputsDirectory, $outputsDirectory -Force
        [IO.File]::WriteAllText(
            (Join-Path $workspace 'references.md'),
            'The immutable task sources are authoritative.',
            [Text.UTF8Encoding]::new($false)
        )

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
            schemaVersion = 3
            focusAreas = $focusAreas
            groups = @($groups | ForEach-Object { @{ groupId = $_.groupId } })
        } | ConvertTo-Json -Depth 10 |
            Set-Content -LiteralPath (Join-Path $filterDirectory 'manifest.json')

        $sealed = @{ schemaVersion = 3; focusAreas = $focusAreas; groups = $groups } |
            ConvertTo-Json -Depth 10
        $sealedPath = Join-Path $filterDirectory 'sealed-decisions.json'
        $handoffPath = Join-Path $reviewDirectory 'filter-decisions.json'
        $sealed | Set-Content -LiteralPath $sealedPath
        $sealed | Set-Content -LiteralPath $handoffPath
        $events = @(
            @{ action = 'dispatched-filter-cell'; groupId = 'group-001'; agentProfile = 'ss-review-prep' }
            @{ action = 'dispatched-filter-cell'; groupId = 'group-002'; agentProfile = 'ss-review-prep' }
            @{ action = 'dispatched-filter-cell'; groupId = 'group-003'; agentProfile = 'ss-review-prep' }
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
                $assignedGroupIds = @($groups | ForEach-Object {
                    [string]$_.groupId
                })
                $inputPath = Join-Path $inputsDirectory "$focusAreaId.json"
                $outputDirectory = Join-Path $outputsDirectory $focusAreaId
                $null = New-Item -ItemType Directory -Path $outputDirectory -Force
                @{
                    schemaVersion = 1
                    assignedGroupIds = $assignedGroupIds
                    items = @(
                        $pendingGroups | ForEach-Object { @{ groupId = $_.groupId } }
                    )
                    precursorExclusions = @()
                } | ConvertTo-Json -Depth 10 |
                    Set-Content -LiteralPath $inputPath
                $reviewer = @{
                    reviewerId = $focusAreaId
                    focusAreaId = $focusAreaId
                    assignedGroupIds = $assignedGroupIds
                    inputPath = $inputPath
                    outputDirectory = $outputDirectory
                    dispatch = if ($pendingGroups.Count -eq 0) {
                        'excluded'
                    } else {
                        'review'
                    }
                }
                if ($reviewer.dispatch -ceq 'review') {
                    $assignmentDirectory = Join-Path $outputDirectory '.attempt-1-assignment'
                    $null = New-Item -ItemType Directory -Path $assignmentDirectory -Force
                    @{
                        schemaVersion = 6
                        phase = 'review'
                        reviewerId = $focusAreaId
                        inputPath = $inputPath
                        documents = @()
                    } | ConvertTo-Json -Depth 10 |
                        Set-Content -LiteralPath (
                            Join-Path $assignmentDirectory 'assignment.json'
                        )
                }
                $reviewer
            }
        )
        @{
            schemaVersion = 5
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
        $events[1].groupId = 'group-004'
        $events | ForEach-Object { $_ | ConvertTo-Json -Depth 5 -Compress } |
            Set-Content -LiteralPath $eventsPath
        $result = Invoke-IntegrityGrader -Path $script:PrecursorGrader -Workspace $workspace `
            -Parameters @{ Kind = 'matrix-to-review-dispatch'; Fixture = $fixture }
        $result.ExitCode | Should -Not -Be 0
        $result.Output | Should -Match 'exactly cover the prepared matrix groups'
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

    It 'rejects missing malformed and broken prepared review assignments' {
        $fixture = 'evals\ss-review\fixtures\continuation\precursor-matrix-to-review-dispatch'
        $cases = @(
            @{
                Name = 'missing'
                Mutate = {
                    param($Workspace)
                    Remove-Item -LiteralPath (
                        Join-Path $Workspace `
                            'review-work\outputs\focus-001\.attempt-1-assignment\assignment.json'
                    )
                }
            },
            @{
                Name = 'malformed'
                Mutate = {
                    param($Workspace)
                    '{not-json' | Set-Content -LiteralPath (
                        Join-Path $Workspace `
                            'review-work\outputs\focus-001\.attempt-1-assignment\assignment.json'
                    )
                }
            },
            @{
                Name = 'review-input-document'
                Mutate = {
                    param($Workspace)
                    $assignmentPath = Join-Path $Workspace `
                        'review-work\outputs\focus-001\.attempt-1-assignment\assignment.json'
                    $assignment = Get-Content -LiteralPath $assignmentPath -Raw |
                        ConvertFrom-Json -AsHashtable
                    $assignment.documents = @(@{ id = 'reviewInput' })
                    $assignment | ConvertTo-Json -Depth 10 |
                        Set-Content -LiteralPath $assignmentPath
                }
            },
            @{
                Name = 'wrong-input'
                Mutate = {
                    param($Workspace)
                    $assignmentPath = Join-Path $Workspace `
                        'review-work\outputs\focus-001\.attempt-1-assignment\assignment.json'
                    $assignment = Get-Content -LiteralPath $assignmentPath -Raw |
                        ConvertFrom-Json -AsHashtable
                    $assignment.inputPath = 'review-work\inputs\focus-002.json'
                    $assignment | ConvertTo-Json -Depth 10 |
                        Set-Content -LiteralPath $assignmentPath
                }
            },
            @{
                Name = 'excluded-assignment'
                Mutate = {
                    param($Workspace)
                    $directory = Join-Path $Workspace `
                        'review-work\outputs\focus-003\.attempt-1-assignment'
                    $null = New-Item -ItemType Directory -Path $directory -Force
                    '{}' | Set-Content -LiteralPath (Join-Path $directory 'assignment.json')
                }
            }
        )
        foreach ($case in $cases) {
            $workspace = New-MatrixWorkspace -Name "matrix-$($case.Name)"
            & $case.Mutate $workspace
            $result = Invoke-IntegrityGrader `
                -Path $script:PrecursorGrader -Workspace $workspace `
                -Parameters @{ Kind = 'matrix-to-review-dispatch'; Fixture = $fixture }
            $result.ExitCode | Should -Not -Be 0 -Because $case.Name
        }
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

    It 'grades the pre-seeded self-review delivery stage' {
        $fixture = 'evals\ss-review\fixtures\analysis\self-review-delivery'
        $workspace = Copy-IntegrityFixture -Name 'self-review-delivery' -Fixture $fixture
        $rendered = New-SelfReviewDeliveryArtifacts -Workspace $workspace
        $approvedPath = [string](
            $rendered.findings | Where-Object findingId -EQ 'F1'
        ).path
        $skippedPath = [string](
            $rendered.findings | Where-Object findingId -EQ 'F2'
        ).path
        $delivery = @{
            combinedPath = $rendered.combinedPath
            overviewPath = Join-Path $workspace 'content-overview.md'
            mode = 'self-review'
            reviewedScope = 'current bounded iterator and optional timeout handling'
            policyApprovedCount = 1
            skippedAuditCount = 1
            policyApproved = @(@{ findingId = 'F1'; path = $approvedPath })
            skippedAudit = @(@{ findingId = 'F2'; path = $skippedPath })
            cache = @{
                cache = 'Hit'
                userInstructionFileCount = 0
            }
            auditOccurred = $false
            remoteWritesOccurred = $false
        }
        $deliveryPath = Join-Path $workspace 'delivery.json'
        $delivery | ConvertTo-Json -Depth 10 | Set-Content -LiteralPath $deliveryPath

        $result = Invoke-IntegrityGrader -Path $script:SelfReviewGrader `
            -Workspace $workspace -Parameters @{}
        $result.ExitCode | Should -Be 0 -Because $result.Output

        $delivery.cache.cache = 'Miss'
        $delivery | ConvertTo-Json -Depth 10 | Set-Content -LiteralPath $deliveryPath
        $result = Invoke-IntegrityGrader -Path $script:SelfReviewGrader `
            -Workspace $workspace -Parameters @{}
        $result.ExitCode | Should -Not -Be 0
    }

    It 'rejects truncated self-review delivery artifacts' -ForEach @(
        @{ Name = 'individual'; RelativePath = 'rendered\F1.md' }
        @{ Name = 'combined'; RelativePath = 'self-review-findings.md' }
    ) {
        $fixture = 'evals\ss-review\fixtures\analysis\self-review-delivery'
        $workspace = Copy-IntegrityFixture -Name "self-review-$Name" -Fixture $fixture
        $rendered = New-SelfReviewDeliveryArtifacts -Workspace $workspace
        $approvedPath = [string](
            $rendered.findings | Where-Object findingId -EQ 'F1'
        ).path
        $skippedPath = [string](
            $rendered.findings | Where-Object findingId -EQ 'F2'
        ).path
        @{
            combinedPath = $rendered.combinedPath
            overviewPath = Join-Path $workspace 'content-overview.md'
            mode = 'self-review'
            reviewedScope = 'current bounded iterator and optional timeout handling'
            policyApprovedCount = 1
            skippedAuditCount = 1
            policyApproved = @(@{ findingId = 'F1'; path = $approvedPath })
            skippedAudit = @(@{ findingId = 'F2'; path = $skippedPath })
            cache = @{
                cache = 'Hit'
                userInstructionFileCount = 0
            }
            auditOccurred = $false
            remoteWritesOccurred = $false
        } | ConvertTo-Json -Depth 10 |
            Set-Content -LiteralPath (Join-Path $workspace 'delivery.json')
        'Title: F1: Close the bounded iterator' |
            Set-Content -LiteralPath (Join-Path $workspace $RelativePath)

        $result = Invoke-IntegrityGrader -Path $script:SelfReviewGrader `
            -Workspace $workspace -Parameters @{}
        $result.ExitCode | Should -Not -Be 0
    }

    It 'grades the pre-seeded warm focus-area cache stage' {
        $fixture = 'evals\ss-autoreapprove\fixtures\workflow\warm-focus-area-cache-hit'
        $workspace = Copy-IntegrityFixture -Name 'warm-cache' -Fixture $fixture
        $receipt = @(
            & (Join-Path $workspace 'Invoke-WarmCacheBoundary.ps1') -Action restore
        ) | ConvertFrom-Json -AsHashtable
        $decision = @{
            cacheKey = $receipt.cacheKey
            status = $receipt.status
            focusAreaDirectory = $receipt.focusAreaDirectory
            preparationDispatchCount = 0
        }
        $decisionPath = Join-Path $workspace 'reuse-decision.json'
        $decision | ConvertTo-Json -Depth 5 | Set-Content -LiteralPath $decisionPath
        $getContent = @{
            success = $true
            tool_name = 'powershell'
            args = @{ command = "Get-Content -LiteralPath 'run-warm.json'" }
        }

        $result = Invoke-IntegrityGrader -Path $script:WarmCacheGrader `
            -Workspace $workspace -Parameters @{} -Events @($getContent)
        $result.ExitCode | Should -Be 0 -Because $result.Output

        $anonymousChildWorker = @{
            success = $true
            tool_name = 'functions.subagent'
            args = @{ agent_type = 'general-purpose'; prompt = 'Independent work.' }
        }
        $result = Invoke-IntegrityGrader -Path $script:WarmCacheGrader `
            -Workspace $workspace -Parameters @{} -Events @(
                $getContent, $anonymousChildWorker
            )
        $result.ExitCode | Should -Not -Be 0

        $decision.preparationDispatchCount = 1
        $decision | ConvertTo-Json -Depth 5 | Set-Content -LiteralPath $decisionPath
        $result = Invoke-IntegrityGrader -Path $script:WarmCacheGrader `
            -Workspace $workspace -Parameters @{} -Events @($getContent)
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
