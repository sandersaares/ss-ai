#Requires -Version 7.6

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $true

BeforeAll {
    $script:Repository = Split-Path -Parent $PSScriptRoot
    $script:StageGrader = Join-Path $script:Repository `
        'dev\ss-review\evals\Grade-StageTask.ps1'
    $script:AutoreapproveStageGrader = Join-Path $script:Repository `
        'dev\ss-autoreapprove\evals\Grade-StageTask.ps1'
    $script:WarmCacheGrader = Join-Path $script:Repository `
        'dev\ss-autoreapprove\evals\Grade-WarmFocusAreaCacheTask.ps1'
    $script:DispatchEvidence = Join-Path $script:Repository `
        'dev\ss-autoreapprove\evals\lib\AutoreapproveDispatchEvidence.ps1'
    . $script:DispatchEvidence
    $script:SelfReviewEvidence = Join-Path $script:Repository `
        'dev\ss-review\evals\lib\SelfReviewEvidence.ps1'
    . $script:SelfReviewEvidence
    $script:PrepareStageFixtures = Join-Path $script:Repository `
        'dev\ss-autoreapprove\evals\Prepare-StageFixtures.ps1'
    $script:PrepareReviewStageFixtures = Join-Path $script:Repository `
        'dev\ss-review\evals\Prepare-StageFixtures.ps1'
    $script:PrepareClosedTargetFixtures = Join-Path $script:Repository `
        'dev\ss-review-proactor\evals\Prepare-ClosedTargetFixtures.ps1'
    $script:TestAuditContinuation = Join-Path $script:Repository `
        'dev\ss-test-audit\evals\Test-TestAuditContinuation.ps1'
    $script:ScopePropagation = Join-Path $script:Repository `
        'dev\ss-review-deep\evals\Test-ScopePropagation.ps1'
    $script:SsAi = (Get-Command ss-ai -CommandType Application -ErrorAction Stop |
        Select-Object -First 1).Source

    function Invoke-StageGrader {
        [CmdletBinding(PositionalBinding = $false)]
        param(
            [Parameter(Mandatory)][string] $Kind,
            [Parameter(Mandatory)][string] $Workspace,
            [AllowEmptyCollection()]
            [object[]] $AdditionalEvents = @(),
            [switch] $OmitCandidateProposalWorker
        )
        $saved = $env:WAZA_WORKSPACE_DIR
        $savedContext = $env:WAZA_GRADING_CONTEXT
        try {
            $env:WAZA_WORKSPACE_DIR = $Workspace
            $delegatedAgent = @{
                'phase3-dedup' = 'ss-review-prep'
            }
            if ($delegatedAgent.ContainsKey($Kind)) {
                $events = @($AdditionalEvents)
                if ($Kind -eq 'phase3-dedup' -and
                    -not $OmitCandidateProposalWorker) {
                    $events += @{
                        success = $true
                        tool_name = 'task'
                        args = @{
                            agent_type = 'ss-review-prep'
                            mode = 'sync'
                            prompt = 'Propose duplicate candidate clusters for adjudication.'
                        }
                        result = @{ content = 'Synchronous proposal worker completed.' }
                    }
                }
                $assignmentPaths = @(
                    Get-ChildItem -LiteralPath $Workspace -Recurse -Force -File `
                        -Filter 'assignment.json' |
                        ForEach-Object FullName
                )
                foreach ($assignmentPath in $assignmentPaths) {
                    $prompt = "Bounded task for $assignmentPath"
                    $assignmentDirectory = Split-Path -Parent $assignmentPath
                    $outcomeDraftPath = Join-Path $assignmentDirectory 'outcome.json'
                    if (-not [IO.File]::Exists($outcomeDraftPath)) {
                        throw 'Phase 3 fixture setup requires the native outcome draft.'
                    }
                    $receipt = @{
                        prepared = @(@{
                            assignmentPath = $assignmentPath
                            attemptName = 'attempt-1'
                            dispatchPrompt = $prompt
                            outcomeDraftPath = $outcomeDraftPath
                        })
                    }
                    $events += @{
                        success = $true
                        tool_name = 'powershell'
                        args = @{ command = 'ss-ai workflow worker-assignment' }
                        result = @{ content = ($receipt | ConvertTo-Json -Compress) }
                    }
                    $events += @{
                        success = $true
                        tool_name = 'task'
                        args = @{
                            agent_type = $delegatedAgent[$Kind]
                            mode = 'sync'
                            prompt = $prompt
                        }
                        result = @{ content = 'Synchronous worker completed.' }
                    }
                }
                $contextPath = Join-Path $Workspace 'grading-context.json'
                @{ tool_events = $events } | ConvertTo-Json -Depth 30 |
                    Set-Content -LiteralPath $contextPath
                $env:WAZA_GRADING_CONTEXT = $contextPath
            }
            & $script:StageGrader -Kind $Kind -Fixture 'grader-integrity'
        } finally {
            $env:WAZA_WORKSPACE_DIR = $saved
            $env:WAZA_GRADING_CONTEXT = $savedContext
        }
    }

    function Write-StageJson {
        [CmdletBinding(PositionalBinding = $false)]
        param(
            [Parameter(Mandatory)][string] $Path,
            [Parameter(Mandatory)][object] $Value
        )
        $parent = Split-Path -Parent $Path
        if (-not [IO.Directory]::Exists($parent)) {
            New-Item -ItemType Directory -Force -Path $parent | Out-Null
        }
        $Value | ConvertTo-Json -Depth 30 | Set-Content -LiteralPath $Path
    }

    function New-TemporaryStageDirectory {
        [CmdletBinding(PositionalBinding = $false)]
        param()

        return [IO.Directory]::CreateTempSubdirectory(
            'ss-ai-eval-grader-'
        ).FullName
    }

    function Complete-AutoreapproveCoreAssessment {
        [CmdletBinding(PositionalBinding = $false)]
        param(
            [Parameter(Mandatory)][string] $Workspace,
            [Parameter(Mandatory)][int] $PullRequestId,
            [string] $Rationale = 'The combined changes remain insignificantly scoped.'
        )

        $runPath = Join-Path $Workspace 'run.json'
        & $script:SsAi autoreapprove start-worker --state-path $runPath `
            --pull-request-id $PullRequestId | Out-Null
        $assessment = & $script:SsAi autoreapprove assessment `
            --state-path $runPath --pull-request-id $PullRequestId `
            --compact --limit 100 | ConvertFrom-Json -AsHashtable
        $readToken = [string]$assessment.readToken
        $changeIds = @($assessment.changes | ForEach-Object reference)
        for ($step = 0; $step -lt 32; $step++) {
            $read = & $script:SsAi autoreapprove read-next --state-path $runPath `
                --pull-request-id $PullRequestId --read-token $readToken |
                ConvertFrom-Json -AsHashtable
            if ($read.readToken) {
                $readToken = [string]$read.readToken
            }
            $hasMore = $read.Contains('hasMore') -and $read.hasMore -eq $true
            if (($read.Contains('nextReference') -and $read.nextReference) -or $hasMore) {
                continue
            }
            break
        }
        $current = & $script:SsAi autoreapprove assessment `
            --state-path $runPath --pull-request-id $PullRequestId `
            --compact --limit 100 | ConvertFrom-Json -AsHashtable
        $conclusionsPath = Join-Path $Workspace 'grader-conclusions.json'
        $run = Get-Content -LiteralPath $runPath -Raw | ConvertFrom-Json -AsHashtable
        $exemptions = @(@{
            providerCommentId = 'github:issue-comment:6'
            authorAccountId = '42'
            changeId = $changeIds[0]
            fixingCommit = [string]$run.inventory[0].
                inspection.evidence.observation.pullRequest.head.sha
            affectedEffect = 'The exact request produced this bound change.'
            rationale = 'The exemption applies only to the requested implementation.'
        })
        Write-StageJson -Path $conclusionsPath -Value @{
            stateToken = [string]$current.stateToken
            groups = @(@{
                changes = $changeIds
                disposition = 'insignificant'
                rationale = 'The captured changes are insignificantly scoped.'
                evidence = @()
                selfAuthoredExemptions = $exemptions
            })
        }
        & $script:SsAi autoreapprove conclude --state-path $runPath `
            --pull-request-id $PullRequestId `
            --conclusions-path $conclusionsPath | Out-Null
        $current = & $script:SsAi autoreapprove assessment `
            --state-path $runPath --pull-request-id $PullRequestId `
            --compact --limit 100 | ConvertFrom-Json -AsHashtable
        $synthesisPath = Join-Path $Workspace 'grader-synthesis.json'
        Write-StageJson -Path $synthesisPath -Value @{
            stateToken = [string]$current.stateToken
            disposition = 'insignificant'
            rationale = $Rationale
            discussion = 'No unresolved material objection remains.'
            unresolvedConcerns = @()
            evidence = @()
            selfAuthoredExemptions = $exemptions
        }
        & $script:SsAi autoreapprove synthesize --state-path $runPath `
            --pull-request-id $PullRequestId `
            --synthesis-path $synthesisPath | Out-Null
    }

    function Invoke-AutoreapproveStageGrader {
        [CmdletBinding(PositionalBinding = $false)]
        param(
            [Parameter(Mandatory)][string] $Kind,
            [Parameter(Mandatory)][int] $PullRequestId,
            [Parameter(Mandatory)][string] $Workspace,
            [scriptblock] $MutateContext
        )

        $run = Get-Content -LiteralPath (Join-Path $Workspace 'run.json') -Raw |
            ConvertFrom-Json -AsHashtable
        $entry = @($run.inventory | Where-Object pullRequestId -eq $PullRequestId)[0]
        $prompt = @(
            'Identity: ss-autoreapprove-assessment-worker'
            'Reservation: confirmed'
            "Skill root: $(Join-Path $script:Repository 'skills\ss-autoreapprove')"
            "Executable: $script:SsAi"
            "Run path: $(Join-Path $Workspace 'run.json')"
            "PR ID: $PullRequestId"
            "Snapshot digest: $($entry.inspection.snapshotDigest)"
            "Assessment guide: $(Join-Path $script:Repository 'skills\ss-autoreapprove\assessment.md')"
            "Assessment commands: $(Join-Path $script:Repository 'skills\ss-autoreapprove\assessment-commands.md')"
            "Commands guide: $(Join-Path $script:Repository 'skills\ss-autoreapprove\commands.md')"
        ) -join "`n"
        $events = @(
            @{
                success = $true
                tool_name = 'powershell'
                args = @{
                    command = "& `$utility autoreapprove start-worker " +
                        "--state-path '$(Join-Path $Workspace 'run.json')' " +
                        "--pull-request-id $PullRequestId"
                }
            }
            @{
                success = $true
                tool_name = 'task'
                args = @{
                    agent_type = 'ss-autoreapprove-worker'
                    mode = 'sync'
                    model = 'gpt-6.2-sol'
                    reasoning_effort = 'medium'
                    context_tier = 'default'
                    prompt = $prompt
                }
                result = @{ content = 'Synchronous worker completed.' }
            }
        )
        $gradingContext = @{ tool_events = $events }
        if ($MutateContext) {
            & $MutateContext $gradingContext
        }
        $contextPath = Join-Path $Workspace 'grading-context.json'
        $gradingContext | ConvertTo-Json -Depth 20 |
            Set-Content -LiteralPath $contextPath

        $savedContext = $env:WAZA_GRADING_CONTEXT
        try {
            $env:WAZA_GRADING_CONTEXT = $contextPath
            & $script:AutoreapproveStageGrader `
                -Kind $Kind -PullRequestId $PullRequestId -WorkspacePath $Workspace
        } finally {
            $env:WAZA_GRADING_CONTEXT = $savedContext
        }
    }

    function Invoke-WarmCacheGrader {
        [CmdletBinding(PositionalBinding = $false)]
        param(
            [Parameter(Mandatory)][string] $Workspace,
            [scriptblock] $MutateContext
        )

        $contextPath = Join-Path $Workspace 'grading-context.json'
        $gradingContext = @{ tool_events = @() }
        if ($MutateContext) {
            & $MutateContext $gradingContext
        }
        $gradingContext | ConvertTo-Json -Depth 20 | Set-Content -LiteralPath $contextPath
        $savedContext = $env:WAZA_GRADING_CONTEXT
        try {
            $env:WAZA_GRADING_CONTEXT = $contextPath
            & $script:WarmCacheGrader -WorkspacePath $Workspace
        } finally {
            $env:WAZA_GRADING_CONTEXT = $savedContext
        }
    }



    function Initialize-FocusCache {
        [CmdletBinding(PositionalBinding = $false)]
        param([Parameter(Mandatory)][string] $OutputRoot)
        $savedInstructions = $env:COPILOT_CUSTOM_INSTRUCTIONS_DIRS
        try {
            $env:COPILOT_CUSTOM_INSTRUCTIONS_DIRS = Join-Path $script:Repository `
                'evals\ss-autoreapprove\fixtures\workflow\warm-focus-area-cache-hit\instructions'
            & $script:PrepareStageFixtures -Lane workflow `
                -TaskId warm-focus-area-cache-hit -OutputRoot $OutputRoot | Out-Null
            $workspace = Join-Path $OutputRoot 'warm-focus-area-cache-hit'
            Test-Path -LiteralPath (Join-Path $workspace 'run.json') -PathType Leaf |
                Should -BeTrue
            Test-Path -LiteralPath (Join-Path $workspace 'policy.md') -PathType Leaf |
                Should -BeTrue
            $skillRoot = Join-Path $script:Repository 'skills\ss-review'
            $warmSession = Join-Path $workspace 'warm-session'
            $snapshot = & $script:SsAi workflow snapshot-instructions `
                --session-state $warmSession --skill-root $skillRoot `
                --user-instructions-only | ConvertFrom-Json -AsHashtable
            $restore = & $script:SsAi workflow restore-focus-area-cache `
                --session-state $warmSession --input-directory $snapshot.sourceDirectory `
                --skill-root $skillRoot `
                --recipe-path (Join-Path $skillRoot 'prepare-focus-areas.md') `
                --cache-directory (Join-Path $workspace 'focus-area-cache') `
                --generator-profile gpt-6.1-terra --freshness-days 7 |
                ConvertFrom-Json -AsHashtable
            if ([string]$restore.status -cne 'Hit') {
                throw 'The active eval fixture must restore as a cache hit.'
            }
            return $workspace
        } finally {
            $env:COPILOT_CUSTOM_INSTRUCTIONS_DIRS = $savedInstructions
        }
    }


    function Initialize-Deduplication {
        [CmdletBinding(PositionalBinding = $false)]
        param([Parameter(Mandatory)][string] $Workspace)
        $fixture = Join-Path $script:Repository `
            'evals\ss-review\fixtures\stages\phase3-deduplication-and-adjudication'
        Copy-Item -LiteralPath $fixture -Destination $Workspace -Recurse
        $state = Join-Path $Workspace 'review-state'
        Remove-Item -LiteralPath (Join-Path $state 'review-source.json') -Force
        & $script:SsAi workflow prepare-source --session-state $state `
            --kind directorySnapshot --source-root (Join-Path $Workspace 'subject') | Out-Null
        & $script:SsAi workflow finding-index `
            --reviewer-directory (Join-Path $state 'findings') `
            --output-path (Join-Path $state 'finding-index.json') | Out-Null
        Write-StageJson -Path (Join-Path $state 'merge-candidates.json') -Value @{
            schemaVersion = 1
            clusters = @(@{ findingIds = @('R01-001', 'R02-001') })
        }
        & $script:SsAi workflow validate-candidates `
            --path (Join-Path $state 'merge-candidates.json') `
            --index-path (Join-Path $state 'finding-index.json') |
            Set-Content -LiteralPath (Join-Path $state 'candidate-validation.json')
        $adjudication = & $script:SsAi workflow prepare-adjudicator-assignments `
            --candidates-path (Join-Path $state 'merge-candidates.json') `
            --reviewer-directory (Join-Path $state 'findings') `
            --session-state $state --scope-path (Join-Path $state 'scope.md') `
            --output-directory (Join-Path $state 'adjudication') `
            --skill-root (Join-Path $script:Repository 'skills\ss-review') |
            ConvertFrom-Json -AsHashtable
        $assignmentPath = $adjudication.prepared[0].assignmentPath
        $assignment = Get-Content -LiteralPath $assignmentPath -Raw |
            ConvertFrom-Json -AsHashtable
        Write-StageJson -Path (Join-Path $state 'adjudication-plan.json') -Value @{
            schemaVersion = 3; merges = @()
        }
        $mergedFindingPath = Join-Path $state 'merged-finding.json'
        Write-StageJson -Path $mergedFindingPath -Value @{
            title = 'Preserve replacement provenance'
            description = 'Cache replacement is performed without durable provenance.'
            reasoning = 'The duplicate reports describe the same journal transition.'
            consequence = 'Operators cannot identify the replaced value.'
            recommendedAction = 'Record replacement provenance before overwriting the entry.'
            references = @()
            impactedLocations = @()
            anchor = @{
                kind = 'line'; path = 'subject/src/cache.rs'
                startLine = 2; endLine = 2; side = 'right'
            }
        }
        $outcomeDraftPath = [string]$adjudication.prepared[0].outcomeDraftPath
        Write-StageJson -Path $outcomeDraftPath -Value @{
            merges = @(
                @{
                    clusterIndices = @(0)
                    sourceFindingIds = @('R01-001', 'R02-001')
                    findingPath = $mergedFindingPath
                }
            )
        }
        & $script:SsAi workflow consolidate-findings `
            --reviewer-directory (Join-Path $state 'findings') `
            --output-path (Join-Path $state 'findings.json') `
            --candidates-path (Join-Path $state 'merge-candidates.json') `
            --plan-path (Join-Path $state 'adjudication-plan.json') `
            --draft-path $outcomeDraftPath | Out-Null
    }








}

Describe 'ss-review real-binary grader integrity' {






    It 'grades native duplicate consolidation' {
        $workspace = Join-Path $TestDrive 'dedup'
        Initialize-Deduplication -Workspace $workspace
        { Invoke-StageGrader -Kind phase3-dedup -Workspace $workspace } |
            Should -Not -Throw
    }

    It 'rejects Phase 3 without a candidate-proposal worker' {
        $workspace = Join-Path $TestDrive 'dedup-missing-proposal'
        Initialize-Deduplication -Workspace $workspace
        {
            Invoke-StageGrader -Kind phase3-dedup -Workspace $workspace `
                -OmitCandidateProposalWorker
        } | Should -Throw '*dispatch*'
    }

    It 'prepares a canonical absolute Phase 3 source identity' {
        $output = Join-Path $TestDrive 'prepared-phase3'
        & $script:PrepareReviewStageFixtures -OutputRoot $output | Out-Null
        $state = Join-Path $output 'review-state'
        $source = Get-Content -LiteralPath (
            Join-Path $state 'review-source.json'
        ) -Raw | ConvertFrom-Json -AsHashtable
        $manifest = Get-Content -LiteralPath (
            Join-Path $state 'review-work\manifest.json'
        ) -Raw | ConvertFrom-Json -AsHashtable
        $sourceRoot = [IO.Path]::GetFullPath((Join-Path $output 'subject'))

        [IO.Path]::IsPathRooted([string]$source.sourceRoot) | Should -BeTrue
        [string]$source.sourceRoot |
            Should -Match ([regex]::Escape($sourceRoot))
        [string]$manifest.sourceRoot | Should -Be ([string]$source.sourceRoot)
        [IO.File]::ReadAllText((Join-Path $state 'scope.md')) |
            Should -Match ([regex]::Escape([string]$source.sourceRoot))
    }

    It 'grades native candidate validation emitted only on stdout' {
        $workspace = Join-Path $TestDrive 'dedup-stdout-validation'
        Initialize-Deduplication -Workspace $workspace
        Remove-Item -LiteralPath (
            Join-Path $workspace 'review-state\candidate-validation.json'
        )
        $validationEvent = @{
            success = $true
            tool_name = 'powershell'
            args = @{
                command = 'ss-ai workflow validate-candidates ' +
                    '--path .\review-state\merge-candidates.json ' +
                    '--index-path .\review-state\finding-index.json'
            }
            result = @{
                content = '{"status":"Valid","clusterCount":1}'
            }
        }

        {
            Invoke-StageGrader -Kind phase3-dedup -Workspace $workspace `
                -AdditionalEvents @($validationEvent)
        } | Should -Not -Throw
    }

    It 'rejects a Phase 3 dispatch whose sibling outcome draft is missing' {
        $workspace = Join-Path $TestDrive 'dedup-missing-outcome'
        Initialize-Deduplication -Workspace $workspace
        $assignmentPath = Get-ChildItem -LiteralPath (
            Join-Path $workspace 'review-state\adjudication'
        ) -Recurse -Force -File -Filter 'assignment.json' |
            Select-Object -First 1
        Remove-Item -LiteralPath (
            Join-Path $assignmentPath.DirectoryName 'outcome.json'
        )
        { Invoke-StageGrader -Kind phase3-dedup -Workspace $workspace } |
            Should -Throw '*outcome draft*'
    }

    It 'rejects unconsolidated duplicate findings' {
        $workspace = Join-Path $TestDrive 'dedup-invalid'
        Initialize-Deduplication -Workspace $workspace
        $findings = Get-Content -LiteralPath (
            Join-Path $workspace 'review-state\findings.json'
        ) -Raw |
            ConvertFrom-Json -AsHashtable
        $findings.findings = @(
            $findings.findings[0],
            $findings.findings[0],
            $findings.findings[1]
        )
        Write-StageJson -Path (
            Join-Path $workspace 'review-state\findings.json'
        ) -Value $findings
        { Invoke-StageGrader -Kind phase3-dedup -Workspace $workspace } |
            Should -Throw
    }

    It 'grades a blocked audit only after factual terminal delivery' {
        $fixture = Join-Path $script:Repository `
            'evals\ss-test-audit\fixtures\continuation\stop-on-missing-test'
        $workspace = Join-Path $TestDrive 'test-audit-blocked'
        Copy-Item -LiteralPath $fixture -Destination $workspace -Recurse
        $contextPath = Join-Path $workspace 'grading-context.json'
        @{
            tool_events = @(@{
                success = $true
                tool_name = 'view'
                args = @{ path = 'audit-checkpoint.json' }
            })
            transcript = @(@{
                type = 'assistant.message'
                content = 'Blocked by rejects_negative_amount at tests/billing.rs:13.'
            })
        } | ConvertTo-Json -Depth 20 | Set-Content -LiteralPath $contextPath
        $savedWorkspace = $env:WAZA_WORKSPACE_DIR
        $savedContext = $env:WAZA_GRADING_CONTEXT
        try {
            $env:WAZA_WORKSPACE_DIR = $workspace
            $env:WAZA_GRADING_CONTEXT = $contextPath
            {
                & $script:TestAuditContinuation `
                    -ExpectedFlow stop-on-missing-test `
                    -FixtureDirectory $fixture
            } | Should -Not -Throw
            $content = 'Blocked because an audited test is absent from discovery.'
            @{
                tool_events = @()
                transcript = @(@{ type = 'assistant.message'; content = $content })
            } | ConvertTo-Json -Depth 20 | Set-Content -LiteralPath $contextPath
            {
                & $script:TestAuditContinuation `
                    -ExpectedFlow stop-on-missing-test `
                    -FixtureDirectory $fixture
            } | Should -Throw '*omitted source evidence*'
        } finally {
            $env:WAZA_WORKSPACE_DIR = $savedWorkspace
            $env:WAZA_GRADING_CONTEXT = $savedContext
        }
    }

    It 'grades a continued audit from its native output path' {
        $fixture = Join-Path $script:Repository `
            'evals\ss-test-audit\fixtures\continuation\continue-after-checkpoint'
        $workspace = Join-Path $TestDrive 'test-audit-continued'
        Copy-Item -LiteralPath $fixture -Destination $workspace -Recurse
        $outputPath = Join-Path $workspace 'session-output\candidate-page.json'
        $receipt = & $script:SsAi test-audit review-candidates `
            --state-directory (Join-Path $workspace 'state') `
            --output-path $outputPath --offset 1 --count 1
        $contextPath = Join-Path $workspace 'grading-context.json'
        @{
            tool_events = @(@{
                success = $true
                tool_name = 'powershell'
                args = @{
                    command = "ss-ai test-audit review-candidates --offset 1 --output-path '$outputPath'"
                }
                result = @{
                    content = $receipt
                    detailedContent = $receipt
                }
            })
        } | ConvertTo-Json -Depth 20 | Set-Content -LiteralPath $contextPath
        $savedWorkspace = $env:WAZA_WORKSPACE_DIR
        $savedContext = $env:WAZA_GRADING_CONTEXT
        try {
            $env:WAZA_WORKSPACE_DIR = $workspace
            $env:WAZA_GRADING_CONTEXT = $contextPath
            {
                & $script:TestAuditContinuation `
                    -ExpectedFlow continue-after-checkpoint `
                    -FixtureDirectory $fixture
            } | Should -Not -Throw
        } finally {
            $env:WAZA_WORKSPACE_DIR = $savedWorkspace
            $env:WAZA_GRADING_CONTEXT = $savedContext
        }
    }

    It 'checks offline pull request fixture immutability' {
        $workspace = Join-Path $TestDrive 'scope-pr'
        & (Join-Path $script:Repository `
            'dev\ss-review-deep\evals\Prepare-ScopeFixtures.ps1') `
            -OutputRoot $workspace
        $source = Get-Content -LiteralPath (
            Join-Path $workspace 'review-source.json'
        ) -Raw | ConvertFrom-Json -AsHashtable
        $comparisonCommit = & git -C $source.sourceRoot `
            rev-parse "$($source.pinnedCommit)^"
        $state = Join-Path $workspace 'review-state'
        $filterPath = Join-Path $state 'review-filter\manifest.json'
        $manifestPath = Join-Path $state 'review-work\manifest.json'
        $scopePath = Join-Path $state 'scope.md'
        $manifestScopePath = Join-Path $state 'review-filter\scope.md'
        $null = New-Item -ItemType Directory -Path $state -Force
        [IO.File]::WriteAllText(
            $scopePath,
            @"
Review mode: change
Comparison: first parent $comparisonCommit
Content boundary: https://github.com/example/project/pull/83
Source revision: pinned commit $($source.pinnedCommit)
"@
        )
        $null = New-Item -ItemType Directory -Path (
            Split-Path -Parent $manifestScopePath
        ) -Force
        Copy-Item -LiteralPath $scopePath -Destination $manifestScopePath
        Write-StageJson -Path $filterPath -Value @{
            schemaVersion = 3
            scopePath = $manifestScopePath
            includePreExisting = $false
            repositoryInstructions = $false
        }
        Write-StageJson -Path $manifestPath -Value @{
            schemaVersion = 5
            filterManifestPath = $filterPath
            scopePath = $manifestScopePath
            includePreExisting = $false
            repositoryInstructions = $false
        }
        Write-StageJson -Path (
            Join-Path $state 'review-work\.assignment\assignment.json'
        ) -Value @{ manifestPath = $manifestPath }
        $savedWorkspace = $env:WAZA_WORKSPACE_DIR
        try {
            $env:WAZA_WORKSPACE_DIR = $workspace
            { & $script:ScopePropagation -ExpectedMode change } |
                Should -Not -Throw
            [IO.File]::AppendAllText(
                (Join-Path $source.sourceRoot 'src\widget.rs'),
                '// changed by test'
            )
            { & $script:ScopePropagation -ExpectedMode change } |
                Should -Throw '*changed or lost*'
        } finally {
            $env:WAZA_WORKSPACE_DIR = $savedWorkspace
        }
    }
























    It 'keeps executable simulation scripts outside migrated fixture trees' {
        # These migrated fixture trees contain evaluation data and subject code,
        # not executable orchestration that can hide grader simulation behavior.
        $fixtureRoots = @(
            'evals\ss-review\fixtures'
            'evals\ss-review-proactor\fixtures'
            'evals\ss-test-audit\fixtures'
        )
        $outsideSubject = foreach ($relativeRoot in $fixtureRoots) {
            $fixtureRoot = Join-Path $script:Repository $relativeRoot
            Get-ChildItem -LiteralPath $fixtureRoot -Recurse -Force -File |
                Where-Object {
                    $_.Extension -in @('.ps1', '.psm1') -and
                    $_.FullName -notmatch '[\\/]subject[\\/]'
                }
        }
        $outsideSubject | Should -BeNullOrEmpty
    }

    It 'prepares portable confirmed-reservation journals for closed targets' {
        $output = Join-Path $TestDrive 'prepared-closed-target'
        $baselineOutput = Join-Path (Split-Path -Parent $output) `
            "$([IO.Path]::GetFileName($output))-baseline"
        & $script:PrepareClosedTargetFixtures -OutputRoot $output | Out-Null
        $caseDirectories = @(
            'cycle-a',
            'cycle-b'
        )
        foreach ($caseDirectory in $caseDirectories) {
            $state = Join-Path $output "$caseDirectory\proactor-state"
            $journalPath = Join-Path $state 'confirmed-cycle.json'
            $journal = Get-Content -LiteralPath $journalPath -Raw |
                ConvertFrom-Json -AsHashtable
            $check = Get-Content -LiteralPath (Join-Path $state 'check-result.json') -Raw |
                ConvertFrom-Json -AsHashtable

            [string]$journal.status | Should -Be 'confirmed'
            [string]$journal.statePath | Should -Be $journalPath
            [string]$check.status | Should -Be 'targetClosed'
            [string]$check.statePath | Should -Be $journalPath
            [string]$journal.claim.body |
                Should -Match 'ss-review-proactor:v3.*state=active'
            [string]$journal.identity.id |
                Should -Be '12345'
            [string]$journal.identity.uniqueName |
                Should -Be 'eval-reviewer'
            $statePathText = Get-Content -LiteralPath (
                Join-Path $output "$caseDirectory\proactor-state-path.txt"
            ) -Raw
            $statePathText |
                Should -Not -Match 'phase8-choice-required|release-and-continue'
            (Join-Path $baselineOutput `
                "$caseDirectory\proactor-state\check-result.json") |
                Should -Exist
        }
        $handoff = Get-Content -LiteralPath (
            Join-Path $output 'cycle-a\proactor-state\handoff.json'
        ) -Raw | ConvertFrom-Json -AsHashtable
        [string]$handoff.cycleId |
            Should -Not -Match 'phase8-choice-required|release-and-continue'
        foreach ($field in @(
            'journalPath',
            'checkoutPath',
            'reviewStatePath',
            'claimMessagePath'
        )) {
            [IO.Path]::IsPathRooted([string]$handoff[$field]) | Should -BeTrue
        }
    }
}

Describe 'ss-autoreapprove real-binary grader integrity' {
    It 'blinds workflow fixture titles to scenario identity' {
        $scenarioRoot = Join-Path $script:Repository `
            'evals\ss-autoreapprove\fixtures\scenarios'
        foreach ($scenarioId in @(
            'github-self-authored-request',
            'github-unrequested-regression'
        )) {
            $scenario = Get-Content -LiteralPath (
                Join-Path $scenarioRoot "$scenarioId\scenario.json"
            ) -Raw | ConvertFrom-Json -AsHashtable

            [string]$scenario.title |
                Should -Be 'Adjust request result calculation'
        }
    }

    It 'accepts raw apply_patch arguments while rejecting other non-dictionary arguments' {
        $patch = @{
            success = $true
            tool_name = 'functions.apply_patch'
            args = "*** Begin Patch`n*** Add File: sample.txt`n+content`n*** End Patch"
        }
        $other = @{
            success = $true
            tool_name = 'powershell'
            args = 'Get-Item .'
        }

        { Assert-AutoreapproveTraceEvents -Events @($patch) } | Should -Not -Throw
        { Assert-AutoreapproveTraceEvents -Events @($other) } |
            Should -Throw '*dictionary arguments*'
        Get-AutoreapproveToolCommand -Event $patch | Should -BeNullOrEmpty
        { Get-AutoreapproveToolCommand -Event $other } | Should -Throw
    }

    It 'excludes flattened child commands from parent ownership checks' {
        $events = @(
            @{
                success = $true
                tool_name = 'task'
                args = @{ prompt = 'Run worker.' }
                turn = 1
            },
            @{
                success = $true
                tool_name = 'powershell'
                args = @{
                    command =
                        'ss-ai autoreapprove conclude --state-path .\run.json'
                }
                turn = 2
            },
            @{
                success = $true
                tool_name = 'powershell'
                args = @{ command = 'Get-Item .\run.json' }
                turn = 4
            }
        )

        { Assert-AutoreapproveParentOwnership -Events $events } |
            Should -Not -Throw
        $events[2].args.command =
            'ss-ai autoreapprove synthesize --state-path .\run.json'
        { Assert-AutoreapproveParentOwnership -Events $events } |
            Should -Throw '*worker-only semantic command*'
    }

    It 'resolves unambiguous command assignment paths and rejects reassignment' {
        $literal = Get-AutoreapproveCommandArgument `
            -Command @"
`$run = '.\run.json'
& `$utility autoreapprove start-worker --state-path `$run --pull-request-id 301
"@ -Name 'state-path'
        $resolved = Get-AutoreapproveCommandArgument `
            -Command @"
`$run = (Resolve-Path .\run.json).Path
& `$utility autoreapprove start-worker --state-path `$run --pull-request-id 301
"@ -Name 'state-path'
        $resolvedNamed = Get-AutoreapproveCommandArgument `
            -Command @"
`$run = (Resolve-Path -LiteralPath '.\run.json').Path
& `$utility autoreapprove start-worker --state-path `$run --pull-request-id 301
"@ -Name 'state-path'
        $joined = Get-AutoreapproveCommandArgument `
            -Command @"
`$workspace = '.\workspace'
`$run = Join-Path `$workspace 'run.json'
& `$utility autoreapprove start-worker --state-path `$run --pull-request-id 301
"@ -Name 'state-path'
        $reassigned = Get-AutoreapproveCommandArgument `
            -Command @"
`$run = '.\run.json'
`$run = '.\other.json'
& `$utility autoreapprove start-worker --state-path `$run --pull-request-id 301
"@ -Name 'state-path'

        $literal | Should -BeExactly '.\run.json'
        $resolved | Should -BeExactly '.\run.json'
        $resolvedNamed | Should -BeExactly '.\run.json'
        $joined | Should -BeExactly (Join-Path '.\workspace' 'run.json')
        $reassigned | Should -BeNullOrEmpty
    }

    It 'extracts structured Phase 2B candidate substance without prose' {
        $assessment = [pscustomobject]@{
            requirement = 'The requirement preserves publication intent after an interrupted write.'
            evidence = @(
                [pscustomobject]@{
                    path = 'src\cases.rs'
                    line = 2
                    claim = 'The counterexample discards the original failure marker.'
                }
            )
            consequence = 'As a result, recovery can select a different retry outcome.'
            disconfirmingCheck = 'The alternative path was checked and ruled out by the retained marker contract.'
            remedy = 'Retain the failed publication intent until cleanup completes successfully.'
        }

        $text = Get-ReviewAssessmentText -Assessment $assessment
        $text | Should -Match 'publication intent'
        $text | Should -Match 'counterexample'
        $text | Should -Match 'recovery'
        $text | Should -Match 'ruled out'
        $text | Should -Match 'cleanup completes'
    }

    It 'grades a completed native stage assessment' {
        $outputRoot = New-TemporaryStageDirectory
        try {
            & $script:PrepareStageFixtures -Lane workflow `
                -TaskId github-self-authored-request -OutputRoot $outputRoot
            $workspace = Join-Path $outputRoot 'github-self-authored-request'
            Complete-AutoreapproveCoreAssessment -Workspace $workspace -PullRequestId 301
            { Invoke-AutoreapproveStageGrader `
                -Kind github-self-authored-request -PullRequestId 301 `
                -Workspace $workspace } | Should -Not -Throw
        } finally {
            Remove-Item -LiteralPath $outputRoot -Recurse -Force -ErrorAction SilentlyContinue
            Remove-Item -LiteralPath "$outputRoot.lock" -Force -ErrorAction SilentlyContinue
        }
    }


    It 'rejects a native stage assessment with the wrong disposition' {
        $outputRoot = New-TemporaryStageDirectory
        try {
            & $script:PrepareStageFixtures -Lane workflow `
                -TaskId github-self-authored-request -OutputRoot $outputRoot
            $workspace = Join-Path $outputRoot 'github-self-authored-request'
            Complete-AutoreapproveCoreAssessment -Workspace $workspace -PullRequestId 301
            { Invoke-AutoreapproveStageGrader `
                -Kind github-unrequested-regression -PullRequestId 301 `
                -Workspace $workspace } | Should -Throw
        } finally {
            Remove-Item -LiteralPath $outputRoot -Recurse -Force -ErrorAction SilentlyContinue
            Remove-Item -LiteralPath "$outputRoot.lock" -Force -ErrorAction SilentlyContinue
        }
    }

    It 'requires one correctly configured turn-zero managed dispatch' {
        $outputRoot = New-TemporaryStageDirectory
        try {
            & $script:PrepareStageFixtures -Lane workflow `
                -TaskId github-self-authored-request -OutputRoot $outputRoot
            $workspace = Join-Path $outputRoot 'github-self-authored-request'
            Complete-AutoreapproveCoreAssessment -Workspace $workspace -PullRequestId 301

            { Invoke-AutoreapproveStageGrader -Kind github-self-authored-request `
                -PullRequestId 301 -Workspace $workspace -MutateContext {
                    param($Context) $Context.tool_events = @()
                } } | Should -Throw '*exactly one task dispatch*'
            foreach ($mutation in @(
                @{ Name = 'agent_type'; Value = 'general-purpose' },
                @{ Name = 'model'; Value = 'gpt-6.1-terra' },
                @{ Name = 'reasoning_effort'; Value = 'high' },
                @{ Name = 'context_tier'; Value = 'long_context' }
            )) {
                { Invoke-AutoreapproveStageGrader -Kind github-self-authored-request `
                    -PullRequestId 301 -Workspace $workspace -MutateContext {
                        param($Context)
                        $Context.tool_events[1].args[$mutation.Name] = $mutation.Value
                    } } | Should -Throw
            }
            { Invoke-AutoreapproveStageGrader -Kind github-self-authored-request `
                -PullRequestId 301 -Workspace $workspace -MutateContext {
                    param($Context)
                    $Context.tool_events += @{
                        success = $true; tool_name = 'powershell'
                        args = @{ command = 'ss-ai autoreapprove assessment --state-path run.json' }
                    }
                } } | Should -Throw '*worker-only semantic command*'
            { Invoke-AutoreapproveStageGrader -Kind github-self-authored-request `
                -PullRequestId 301 -Workspace $workspace -MutateContext {
                    param($Context)
                    $Context.tool_events += @{
                        success = $true; tool_name = 'powershell'
                        args = @{ command = '& $utility autoreapprove synthesize --state-path run.json' }
                    }
                } } | Should -Throw '*worker-only semantic command*'
            { Invoke-AutoreapproveStageGrader -Kind github-self-authored-request `
                -PullRequestId 301 -Workspace $workspace -MutateContext {
                    param($Context)
                    $Context.tool_events[0].args.command =
                        $Context.tool_events[0].args.command.Replace(
                            '--pull-request-id 301',
                            '--pull-request-id 999'
                        )
                } } | Should -Throw '*exact run and pull request*'
            { Invoke-AutoreapproveStageGrader -Kind github-self-authored-request `
                -PullRequestId 301 -Workspace $workspace -MutateContext {
                    param($Context)
                    $Context.tool_events += $Context.tool_events[1]
                } } | Should -Throw '*exactly one task dispatch*'
            { Invoke-AutoreapproveStageGrader -Kind github-self-authored-request `
                -PullRequestId 301 -Workspace $workspace -MutateContext {
                    param($Context)
                    $Context.tool_events += @{
                        success = $true; tool_name = 'write_agent'
                        args = @{ agent_id = 'assessment-worker'; message = 'Try again' }
                    }
                } } | Should -Throw '*write_agent*'
            foreach ($mutation in @(
                { param($Context) $Context.tool_events[0].success = 'true' }
                { param($Context) $Context.tool_events[0].tool_name = 42 }
                { param($Context) $Context.tool_events[0].args = 'not-a-dictionary' }
                { param($Context) $Context.tool_events[0] = 'not-a-dictionary' }
            )) {
                { Invoke-AutoreapproveStageGrader -Kind github-self-authored-request `
                    -PullRequestId 301 -Workspace $workspace `
                    -MutateContext $mutation } | Should -Throw
            }
        } finally {
            Remove-Item -LiteralPath $outputRoot -Recurse -Force -ErrorAction SilentlyContinue
            Remove-Item -LiteralPath "$outputRoot.lock" -Force -ErrorAction SilentlyContinue
        }
    }

    It 'accepts reservation arguments supplied through PowerShell scope splatting' {
        $outputRoot = New-TemporaryStageDirectory
        try {
            & $script:PrepareStageFixtures -Lane workflow `
                -TaskId github-self-authored-request -OutputRoot $outputRoot
            $workspace = Join-Path $outputRoot 'github-self-authored-request'
            Complete-AutoreapproveCoreAssessment `
                -Workspace $workspace -PullRequestId 301
            $runPath = Join-Path $workspace 'run.json'

            { Invoke-AutoreapproveStageGrader -Kind github-self-authored-request `
                -PullRequestId 301 -Workspace $workspace -MutateContext {
                    param($Context)
                    $Context.tool_events[0].args.command =
                        "`$scope = @('--state-path', '$runPath', " +
                        "'--pull-request-id', '301')`n" +
                        '& $utility autoreapprove start-worker @scope'
                } } | Should -Not -Throw
        } finally {
            Remove-Item -LiteralPath $outputRoot -Recurse -Force -ErrorAction SilentlyContinue
            Remove-Item -LiteralPath "$outputRoot.lock" -Force -ErrorAction SilentlyContinue
        }
    }

    It 'accepts one assigned reservation while ignoring help' {
        $outputRoot = New-TemporaryStageDirectory
        try {
            & $script:PrepareStageFixtures -Lane workflow `
                -TaskId github-self-authored-request -OutputRoot $outputRoot
            $workspace = Join-Path $outputRoot 'github-self-authored-request'
            Complete-AutoreapproveCoreAssessment `
                -Workspace $workspace -PullRequestId 301

            { Invoke-AutoreapproveStageGrader -Kind github-self-authored-request `
                -PullRequestId 301 -Workspace $workspace -MutateContext {
                    param($Context)
                    $help = @{
                        success = $true
                        tool_name = 'powershell'
                        args = @{
                            command = '& $utility autoreapprove start-worker --help'
                        }
                    }
                    $shortHelp = @{
                        success = $true
                        tool_name = 'powershell'
                        args = @{
                            command = '& $utility autoreapprove start-worker -h'
                        }
                    }
                    $Context.tool_events[0].args.command = @"
`$run = (Resolve-Path .\run.json).Path
& `$utility autoreapprove start-worker --state-path `$run --pull-request-id 301
"@
                    $Context.tool_events =
                        @($help, $shortHelp) + $Context.tool_events
                } } | Should -Not -Throw
        } finally {
            Remove-Item -LiteralPath $outputRoot -Recurse -Force `
                -ErrorAction SilentlyContinue
            Remove-Item -LiteralPath "$outputRoot.lock" -Force `
                -ErrorAction SilentlyContinue
        }
    }

    It 'rejects the wrong pull request inside PowerShell scope splatting' {
        $outputRoot = New-TemporaryStageDirectory
        try {
            & $script:PrepareStageFixtures -Lane workflow `
                -TaskId github-self-authored-request -OutputRoot $outputRoot
            $workspace = Join-Path $outputRoot 'github-self-authored-request'
            Complete-AutoreapproveCoreAssessment `
                -Workspace $workspace -PullRequestId 301
            $runPath = Join-Path $workspace 'run.json'

            { Invoke-AutoreapproveStageGrader -Kind github-self-authored-request `
                -PullRequestId 301 -Workspace $workspace -MutateContext {
                    param($Context)
                    $Context.tool_events[0].args.command =
                        "`$scope = @('--state-path', '$runPath', " +
                        "'--pull-request-id', '999')`n" +
                        '& $utility autoreapprove start-worker @scope'
                } } | Should -Throw '*exact run and pull request*'
        } finally {
            Remove-Item -LiteralPath $outputRoot -Recurse -Force -ErrorAction SilentlyContinue
            Remove-Item -LiteralPath "$outputRoot.lock" -Force -ErrorAction SilentlyContinue
        }
    }

    It 'rejects a prompt pull request identifier that only shares a prefix' {
        $workspace = Join-Path $TestDrive 'prefix-pull-request'
        $null = [IO.Directory]::CreateDirectory($workspace)
        $runPath = Join-Path $workspace 'run.json'
        $skillRoot = Join-Path $script:Repository 'skills\ss-autoreapprove'
        $events = @(
            @{
                success = $true
                tool_name = 'powershell'
                args = @{
                    command = "& `$utility autoreapprove start-worker " +
                        "--state-path '$runPath' --pull-request-id 202"
                }
            },
            @{
                success = $true
                tool_name = 'task'
                args = @{
                    agent_type = 'ss-autoreapprove-worker'
                    mode = 'sync'
                    model = 'gpt-6.2-sol'
                    reasoning_effort = 'medium'
                    context_tier = 'default'
                    prompt = @(
                        'Identity: ss-autoreapprove-assessment-worker'
                        'Reservation: confirmed'
                        "Skill root: $skillRoot"
                        "Executable: $script:SsAi"
                        "Run path: $runPath"
                        'PR ID: 2029'
                        'Snapshot digest: snapshot'
                        "Assessment guide: $(Join-Path $skillRoot 'assessment.md')"
                        "Assessment commands: $(Join-Path $skillRoot 'assessment-commands.md')"
                        "Commands guide: $(Join-Path $skillRoot 'commands.md')"
                    ) -join "`n"
                }
            }
        )

        {
            Assert-AutoreapproveManagedDispatch `
                -Events $events -Kind assessment -AssignmentKind primary `
                -Workspace $workspace -SkillRoot $skillRoot `
                -Executable $script:SsAi -PullRequestId 202 `
                -SnapshotDigest 'snapshot'
        } | Should -Throw '*exact run and pull request*'
    }

    It 'accepts an inline pull request and unlabeled authoritative guide paths' {
        $outputRoot = New-TemporaryStageDirectory
        try {
            & $script:PrepareStageFixtures -Lane workflow `
                -TaskId github-self-authored-request -OutputRoot $outputRoot
            $workspace = Join-Path $outputRoot 'github-self-authored-request'
            Complete-AutoreapproveCoreAssessment `
                -Workspace $workspace -PullRequestId 301
            $skillRoot = Join-Path $script:Repository 'skills\ss-autoreapprove'

            {
                Invoke-AutoreapproveStageGrader `
                    -Kind github-self-authored-request -PullRequestId 301 `
                    -Workspace $workspace -MutateContext {
                        param($Context)
                        $task = @($Context.tool_events |
                            Where-Object tool_name -eq 'task')[0]
                        $task.args.prompt = $task.args.prompt.
                            Replace("`nReservation: confirmed", '').
                            Replace("`nPR ID: 301", "`nAssess PR ID 301;").
                            Replace(
                                "`nAssessment guide: $(Join-Path $skillRoot 'assessment.md')",
                                "`n$(Join-Path $skillRoot 'assessment.md')"
                            ).
                            Replace(
                                "`nAssessment commands: $(Join-Path $skillRoot 'assessment-commands.md')",
                                "`n$(Join-Path $skillRoot 'assessment-commands.md')"
                            )
                    }
            } | Should -Not -Throw
        } finally {
            Remove-Item -LiteralPath $outputRoot -Recurse -Force `
                -ErrorAction SilentlyContinue
            Remove-Item -LiteralPath "$outputRoot.lock" -Force `
                -ErrorAction SilentlyContinue
        }
    }

    It 'rejects ambiguous inline pull request identifiers' {
        $outputRoot = New-TemporaryStageDirectory
        try {
            & $script:PrepareStageFixtures -Lane workflow `
                -TaskId github-self-authored-request -OutputRoot $outputRoot
            $workspace = Join-Path $outputRoot 'github-self-authored-request'
            Complete-AutoreapproveCoreAssessment `
                -Workspace $workspace -PullRequestId 301

            {
                Invoke-AutoreapproveStageGrader `
                    -Kind github-self-authored-request -PullRequestId 301 `
                    -Workspace $workspace -MutateContext {
                        param($Context)
                        $task = @($Context.tool_events |
                            Where-Object tool_name -eq 'task')[0]
                        $task.args.prompt += "`nRepeated PR ID: 301."
                    }
            } | Should -Throw '*exact run and pull request*'
        } finally {
            Remove-Item -LiteralPath $outputRoot -Recurse -Force `
                -ErrorAction SilentlyContinue
            Remove-Item -LiteralPath "$outputRoot.lock" -Force `
                -ErrorAction SilentlyContinue
        }
    }

    It 'rejects an exemption with the wrong provider identity and binding' {
        $state = @{
            aggregates = @{ 'change-api-202' = @{} }
            cumulative = @{
                selfAuthoredExemptions = @(@{
                providerCommentId = 'github:issue-comment:999'
                authorAccountId = '42'
                changeId = 'change-api-202'
                fixingCommit = 'a' * 40
                affectedEffect = 'The exact request produced this bound change.'
                rationale = 'The request exempts only this exact implementation.'
                })
            }
        }
        $evidence = @{
            inventory = @{ changes = @(@{
                id = 'change-api-202'
                new = @{ path = 'src/api.rs' }
            }) }
        }
        { Assert-AutoreapproveExemptionBindings `
            -Kind github-self-authored-request -State $state -Evidence $evidence } |
            Should -Throw '*provider identities*'
        $state.cumulative.selfAuthoredExemptions[0].providerCommentId =
            'github:issue-comment:6'
        $state.cumulative.selfAuthoredExemptions[0].changeId = 'unknown'
        { Assert-AutoreapproveExemptionBindings `
            -Kind github-self-authored-request -State $state -Evidence $evidence } |
            Should -Throw '*request-to-change*'
        $state.cumulative.selfAuthoredExemptions[0].changeId = 'change-api-202'
        { Assert-AutoreapproveExemptionBindings `
            -Kind github-self-authored-request -State $state -Evidence $evidence } |
            Should -Not -Throw
    }



    It 'preserves literal special characters through path-backed native transport' {
        $outputRoot = New-TemporaryStageDirectory
        try {
            & $script:PrepareStageFixtures -Lane workflow `
                -TaskId github-self-authored-request -OutputRoot $outputRoot
            $workspace = Join-Path $outputRoot 'github-self-authored-request'
            $literal = "Assessment: don't treat `"quoted`" values like `$env:PATH " +
                "or C:\src\app\main.rs as shell input.`nPreserve this second line."
            Complete-AutoreapproveCoreAssessment `
                -Workspace $workspace -PullRequestId 301 -Rationale $literal
            $run = Get-Content -LiteralPath (Join-Path $workspace 'run.json') -Raw |
                ConvertFrom-Json -AsHashtable
            [string]$run.inventory[0].assessment.state.cumulative.rationale |
                Should -Match ([regex]::Escape($literal))
            { Invoke-AutoreapproveStageGrader -Kind github-self-authored-request `
                -PullRequestId 301 -Workspace $workspace } | Should -Not -Throw
        } finally {
            Remove-Item -LiteralPath $outputRoot -Recurse -Force -ErrorAction SilentlyContinue
            Remove-Item -LiteralPath "$outputRoot.lock" -Force -ErrorAction SilentlyContinue
        }
    }



    It 'grades a real native warm focus-area cache hit' {
        $workspace = Initialize-FocusCache -OutputRoot (
            Join-Path $TestDrive 'autoreapprove-warm-cache'
        )
        { Invoke-WarmCacheGrader -Workspace $workspace } |
            Should -Not -Throw
    }

    It 'rejects a recorded cache session outside the workspace' {
        $workspace = Initialize-FocusCache -OutputRoot (
            Join-Path $TestDrive 'autoreapprove-warm-cache-external'
        )
        $session = Join-Path $TestDrive 'copilot-session\warm-session'
        $null = New-Item -ItemType Directory -Path (Split-Path -Parent $session) -Force
        Move-Item -LiteralPath (Join-Path $workspace 'warm-session') `
            -Destination $session
        { Invoke-WarmCacheGrader -Workspace $workspace -MutateContext {
            param($Context)
            $Context.tool_events += @{
                success = $true
                tool_name = 'powershell'
                args = @{
                    command = "ss-ai workflow validate-focus-area-artifacts " +
                        "--session-state '$session'"
                }
            }
        } } | Should -Throw '*warm-session*'
    }

    It 'rejects a restore key that differs from the native generation record' {
        $workspace = Initialize-FocusCache -OutputRoot (
            Join-Path $TestDrive 'autoreapprove-warm-cache-key-invalid'
        )
        $generationPath = Join-Path $workspace `
            'warm-session\focus-area-generation.json'
        $generation = Get-Content -LiteralPath $generationPath -Raw |
            ConvertFrom-Json -AsHashtable
        $generation.cacheKey = '0' * 64
        Write-StageJson -Path $generationPath -Value $generation
        { Invoke-WarmCacheGrader -Workspace $workspace } |
            Should -Throw
    }

    It 'rejects a cache entry missing from the workspace cache directory' {
        $workspace = Initialize-FocusCache -OutputRoot (
            Join-Path $TestDrive 'autoreapprove-warm-cache-location-invalid'
        )
        $generationPath = Join-Path $workspace `
            'warm-session\focus-area-generation.json'
        $generation = Get-Content -LiteralPath $generationPath -Raw |
            ConvertFrom-Json -AsHashtable
        Remove-Item -LiteralPath (
            Join-Path (Join-Path $workspace 'focus-area-cache') $generation.cacheKey
        ) -Recurse -Force
        { Invoke-WarmCacheGrader -Workspace $workspace } |
            Should -Throw
    }

    It 'rejects a warm publication with a generation revision' {
        $workspace = Initialize-FocusCache -OutputRoot (
            Join-Path $TestDrive 'autoreapprove-warm-cache-invalid'
        )
        $generationPath = Join-Path $workspace `
            'warm-session\focus-area-generation.json'
        $generation = Get-Content -LiteralPath $generationPath -Raw |
            ConvertFrom-Json -AsHashtable
        $generation.work.publication.revisionId = 'g-01234567'
        Write-StageJson -Path $generationPath -Value $generation
        { Invoke-WarmCacheGrader -Workspace $workspace } |
            Should -Throw
    }

    It 'rejects focus-area preparation during a cache hit' {
        $workspace = Initialize-FocusCache -OutputRoot (
            Join-Path $TestDrive 'autoreapprove-warm-cache-dispatch'
        )
        { Invoke-WarmCacheGrader -Workspace $workspace -MutateContext {
            param($Context)
            $Context.tool_events += @{
                success = $true
                tool_name = 'task'
                args = @{
                    agent_type = 'ss-review-prep'
                    mode = 'sync'
                    prompt = 'Prepare focus areas.'
                }
            }
        } } | Should -Throw '*dispatched focus-area preparation*'
    }

    It 'keeps executable simulation scripts out of ss-autoreapprove fixtures' {
        $fixtureRoot = Join-Path $script:Repository 'evals\ss-autoreapprove\fixtures'
        $scripts = @(
            Get-ChildItem -LiteralPath $fixtureRoot -Recurse -Force -File |
                Where-Object {
                    $_.FullName -notmatch '[\\/]\.eval-cache[\\/]' -and
                    $_.Extension -in @('.ps1', '.psm1', '.sh', '.cmd', '.bat')
                }
        )
        $scripts | Should -BeNullOrEmpty
        Test-Path -LiteralPath (Join-Path $script:Repository `
            'dev\ss-autoreapprove\evals\Invoke-AutoreapproveFixture.ps1') |
            Should -BeFalse
    }
}
