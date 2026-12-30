#Requires -Version 7.6

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $true

BeforeAll {
    $script:Repository = Split-Path -Parent $PSScriptRoot
    $script:StageGrader = Join-Path $script:Repository `
        'dev\ss-review\evals\Grade-StageTask.ps1'
    $script:SelfReviewEvidence = Join-Path $script:Repository `
        'dev\ss-review\evals\lib\SelfReviewEvidence.ps1'
    . $script:SelfReviewEvidence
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
                        Where-Object {
                            $assignment = Get-Content -LiteralPath $_.FullName -Raw |
                                ConvertFrom-Json -AsHashtable
                            [string]$assignment.phase -ceq 'adjudicate'
                        } |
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

    function Initialize-Deduplication {
        [CmdletBinding(PositionalBinding = $false)]
        param([Parameter(Mandatory)][string] $Workspace)
        & $script:PrepareReviewStageFixtures -OutputRoot $Workspace | Out-Null
        $state = Join-Path $Workspace 'review-state'
        Remove-Item -LiteralPath (Join-Path $state 'review-source.json') `
            -Force -ErrorAction SilentlyContinue
        & $script:SsAi workflow prepare-source --session-state $state `
            --kind directorySnapshot --source-root (Join-Path $Workspace 'subject') | Out-Null
        & $script:SsAi workflow finding-index `
            --reviewer-directory (Join-Path $state 'findings') `
            --output-path (Join-Path $state 'finding-index.json') | Out-Null
        Write-StageJson -Path (Join-Path $state 'merge-candidates.json') -Value @{
            schemaVersion = 1
            clusters = @(@{ findingIds = @('focus-001-1', 'focus-001-3') })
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
                kind = 'line'; path = 'src/cache.rs'
                startLine = 2; endLine = 2; side = 'right'
            }
        }
        $outcomeDraftPath = [string]$adjudication.prepared[0].outcomeDraftPath
        Write-StageJson -Path $outcomeDraftPath -Value @{
            merges = @(
                @{
                    clusterIndices = @(0)
                    sourceFindingIds = @('focus-001-1', 'focus-001-3')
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
