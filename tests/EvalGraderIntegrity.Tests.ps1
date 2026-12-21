#Requires -Version 7.6

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $true

BeforeAll {
    $script:Repository = Split-Path -Parent $PSScriptRoot
    $script:Phase2BGrader = Join-Path $script:Repository `
        'dev\ss-review\evals\Grade-Phase2BWorkerTask.ps1'
    $script:StageGrader = Join-Path $script:Repository `
        'dev\ss-review\evals\Grade-StageTask.ps1'
    $script:SsAi = (Get-Command ss-ai -CommandType Application -ErrorAction Stop |
        Select-Object -First 1).Source

    function Invoke-StageGrader {
        [CmdletBinding(PositionalBinding = $false)]
        param(
            [Parameter(Mandatory)][string] $Kind,
            [Parameter(Mandatory)][string] $Workspace
        )
        $saved = $env:WAZA_WORKSPACE_DIR
        try {
            $env:WAZA_WORKSPACE_DIR = $Workspace
            & $script:StageGrader -Kind $Kind -Fixture 'grader-integrity'
        } finally {
            $env:WAZA_WORKSPACE_DIR = $saved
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

    function Initialize-Phase1Inventory {
        [CmdletBinding(PositionalBinding = $false)]
        param([Parameter(Mandatory)][string] $Workspace)
        Copy-Item -LiteralPath (Join-Path $script:Repository `
            'evals\ss-review\fixtures\stages\phase1-inventory-and-overview-prep') `
            -Destination $Workspace -Recurse
        & $script:SsAi workflow prepare-source --session-state $Workspace `
            --kind directorySnapshot --source-root $Workspace | Out-Null
        & $script:SsAi workflow build-file-inventory --session-state $Workspace `
            --mode existing-state --include-path subject `
            --output-path (Join-Path $Workspace 'file-inventory.json') | Out-Null
        & $script:SsAi workflow group-file-inventory `
            --inventory-path (Join-Path $Workspace 'file-inventory.json') `
            --output-path (Join-Path $Workspace 'file-inventory-grouped.json') | Out-Null
        'Subject overview.' | Set-Content -LiteralPath (
            Join-Path $Workspace 'content-overview.md'
        )
    }

    function Initialize-FocusCache {
        [CmdletBinding(PositionalBinding = $false)]
        param([Parameter(Mandatory)][string] $Workspace)
        $fixture = Join-Path $script:Repository `
            'evals\ss-review\fixtures\stages\phase1-focus-area-prep'
        Copy-Item -LiteralPath $fixture -Destination $Workspace -Recurse
        $instructions = Join-Path $Workspace 'instructions'
        $skillRoot = Join-Path $script:Repository 'skills\ss-review'
        $savedInstructions = $env:COPILOT_CUSTOM_INSTRUCTIONS_DIRS
        try {
            $env:COPILOT_CUSTOM_INSTRUCTIONS_DIRS = $instructions
            $coldSession = Join-Path $Workspace 'focus-session-cold'
            $snapshot = & $script:SsAi workflow snapshot-instructions `
                --session-state $coldSession --skill-root $skillRoot `
                --user-instructions-only | ConvertFrom-Json -AsHashtable
            $restore = & $script:SsAi workflow restore-focus-area-cache `
                --session-state $coldSession --input-directory $snapshot.sourceDirectory `
                --skill-root $skillRoot `
                --recipe-path (Join-Path $skillRoot 'prepare-focus-areas.md') `
                --cache-directory (Join-Path $Workspace 'focus-cache') `
                --generator-profile gpt-6.1-terra --freshness-days 7 |
                ConvertFrom-Json -AsHashtable
            $restore | ConvertTo-Json -Depth 10 |
                Set-Content -LiteralPath (Join-Path $coldSession 'cold-restore.json')
            $generation = & $script:SsAi workflow begin-focus-area-generation `
                --session-state $coldSession `
                --preparation-identity $restore.preparationIdentity |
                ConvertFrom-Json -AsHashtable
            & $script:SsAi workflow index-focus-area-sources `
                --session-state $coldSession --generation-id $generation.generationId |
                Out-Null
            $index = Get-Content -LiteralPath (
                Join-Path $generation.sessionState 'instruction-set-source\focus-area-index.json'
            ) -Raw | ConvertFrom-Json -AsHashtable
            $sectionIds = @{}
            foreach ($section in @($index.sections)) {
                $sectionIds[[string]$section.title] = [string]$section.id
            }
            Write-StageJson `
                -Path (Join-Path $generation.sessionState 'focus-area-groups.json') `
                -Value @{
                    schemaVersion = 1
                    normativeLinks = @('l1')
                    unresolvedNormativeImports = @()
                    excludedSectionIds = @($sectionIds['Operational notes'])
                    focusAreas = @(
                        @{
                            id = 'panic'; title = 'Panic contract'
                            sectionIds = @(
                                $sectionIds['Panic policy'],
                                $sectionIds['Panic propagation']
                            ); sectionOverrides = @()
                        },
                        @{
                            id = 'batch'; title = 'Batch durability'
                            sectionIds = @(
                                $sectionIds['Batch state consistency'],
                                $sectionIds['Record progress durability']
                            ); sectionOverrides = @()
                        },
                        @{
                            id = 'public-api'; title = 'Public API'
                            sectionIds = @(
                                $sectionIds['Normative linkage'],
                                $sectionIds['Public API requirement']
                            ); sectionOverrides = @()
                        }
                    )
                }
            & $script:SsAi workflow publish-focus-areas `
                --session-state $coldSession | Out-Null
            & $script:SsAi workflow save-focus-area-cache `
                --session-state $coldSession | Out-Null

            $warmSession = Join-Path $Workspace 'focus-session-warm'
            $warmSnapshot = & $script:SsAi workflow snapshot-instructions `
                --session-state $warmSession --skill-root $skillRoot `
                --user-instructions-only | ConvertFrom-Json -AsHashtable
            & $script:SsAi workflow restore-focus-area-cache `
                --session-state $warmSession `
                --input-directory $warmSnapshot.sourceDirectory `
                --skill-root $skillRoot `
                --recipe-path (Join-Path $skillRoot 'prepare-focus-areas.md') `
                --cache-directory (Join-Path $Workspace 'focus-cache') `
                --generator-profile gpt-6.1-terra --freshness-days 7 |
                Set-Content -LiteralPath (Join-Path $warmSession 'warm-restore.json')
        } finally {
            $env:COPILOT_CUSTOM_INSTRUCTIONS_DIRS = $savedInstructions
        }
    }

    function Initialize-Writeup {
        [CmdletBinding(PositionalBinding = $false)]
        param([Parameter(Mandatory)][string] $Workspace)
        New-Item -ItemType Directory -Force `
            -Path (Join-Path $Workspace 'review-work'), (Join-Path $Workspace 'findings') |
            Out-Null
        $finding = @{
            schemaVersion = 1
            id = 'VALIDATOR-001'
            origin = 'reviewer'
            sourceFindingIds = @('VALIDATOR-001')
            title = 'Validate parser index'
            description = 'The parser indexes without checking the bound.'
            reasoning = 'The selected contract rejects values above the bound.'
            consequence = 'Malformed input can panic.'
            recommendedAction = 'Check the bound.'
            references = @()
            impactedLocations = @()
            anchor = @{
                kind = 'line'; path = 'subject/src/validator.rs'
                startLine = 2; endLine = 2; side = 'right'
            }
        }
        Write-StageJson -Path (Join-Path $Workspace 'findings\reviewer-1.json') -Value @{
            schemaVersion = 4; kind = 'reviewer'; reviewerId = 'reviewer-1'
            focusArea = 'Parser bounds'; findings = @($finding)
        }
        Write-StageJson -Path (Join-Path $Workspace 'review-work\writeup-manifest.json') `
            -Value @{ schemaVersion = 1; items = @(@{ id = 'writeup-1' }) }
        Write-StageJson -Path (Join-Path $Workspace 'review-work\manifest.json') `
            -Value @{
                writeupManifestPath = Join-Path $Workspace 'review-work\writeup-manifest.json'
            }
        & $script:SsAi workflow finding-index `
            --reviewer-directory (Join-Path $Workspace 'findings') `
            --output-path (Join-Path $Workspace 'review-work\findings-index.json') |
            Out-Null
    }

    function Initialize-Deduplication {
        [CmdletBinding(PositionalBinding = $false)]
        param([Parameter(Mandatory)][string] $Workspace)
        $fixture = Join-Path $script:Repository `
            'evals\ss-review\fixtures\stages\phase3-deduplication-and-adjudication'
        Copy-Item -LiteralPath $fixture -Destination $Workspace -Recurse
        & $script:SsAi workflow prepare-source --session-state $Workspace `
            --kind directorySnapshot --source-root $Workspace | Out-Null
        & $script:SsAi workflow finding-index `
            --reviewer-directory (Join-Path $Workspace 'reviewers') `
            --output-path (Join-Path $Workspace 'finding-index.json') | Out-Null
        Write-StageJson -Path (Join-Path $Workspace 'merge-candidates.json') -Value @{
            schemaVersion = 1
            clusters = @(@{ findingIds = @('R01-001', 'R02-001') })
        }
        & $script:SsAi workflow validate-candidates `
            --path (Join-Path $Workspace 'merge-candidates.json') `
            --index-path (Join-Path $Workspace 'finding-index.json') |
            Set-Content -LiteralPath (Join-Path $Workspace 'candidate-validation.json')
        $adjudication = & $script:SsAi workflow prepare-adjudicator-assignments `
            --candidates-path (Join-Path $Workspace 'merge-candidates.json') `
            --reviewer-directory (Join-Path $Workspace 'reviewers') `
            --session-state $Workspace --scope-path (Join-Path $Workspace 'scope.md') `
            --output-directory (Join-Path $Workspace 'adjudication') `
            --skill-root (Join-Path $script:Repository 'skills\ss-review') |
            ConvertFrom-Json -AsHashtable
        $assignmentPath = $adjudication.prepared[0].assignmentPath
        $assignment = Get-Content -LiteralPath $assignmentPath -Raw |
            ConvertFrom-Json -AsHashtable
        Write-StageJson -Path (Join-Path $Workspace 'adjudication-plan.json') -Value @{
            schemaVersion = 3; merges = @()
        }
        Write-StageJson -Path $assignment.outputPath -Value @{
            merges = @(
                @{
                    clusterIndices = @(0)
                    sourceFindingIds = @('R01-001', 'R02-001')
                    findingPath = Join-Path $Workspace 'seed\merged-finding.json'
                }
            )
        }
        & $script:SsAi workflow consolidate-findings `
            --reviewer-directory (Join-Path $Workspace 'reviewers') `
            --output-path (Join-Path $Workspace 'findings.json') `
            --candidates-path (Join-Path $Workspace 'merge-candidates.json') `
            --plan-path (Join-Path $Workspace 'adjudication-plan.json') `
            --draft-path $assignment.outputPath | Out-Null
    }

    function Initialize-Synthesis {
        [CmdletBinding(PositionalBinding = $false)]
        param([Parameter(Mandatory)][string] $Workspace)
        Copy-Item -LiteralPath (Join-Path $script:Repository `
            'evals\ss-review\fixtures\workers\phase4-synthesis-and-subsumption') `
            -Destination $Workspace -Recurse
        $artifact = Join-Path $Workspace 'findings.json'
        & $script:SsAi workflow add-finding --artifact-path $artifact `
            --finding-path (Join-Path $Workspace 'seed\synthesis-finding.json') `
            --origin synthesis --source-id F-101 --source-id F-102 | Out-Null
        Write-StageJson -Path (Join-Path $Workspace 'removal-plan.json') -Value @{
            schemaVersion = 1
            removals = @(
                @{ findingId = 'F-101'; reason = 'Subsumed by the synthesis.' },
                @{ findingId = 'F-102'; reason = 'Subsumed by the synthesis.' }
            )
        }
        & $script:SsAi workflow remove-finding --artifact-path $artifact `
            --plan-path (Join-Path $Workspace 'removal-plan.json') `
            --now-utc '2026-12-21T08:00:00Z' --require-subsumed | Out-Null
        foreach ($id in @('F-105', 'F-106')) {
            & $script:SsAi workflow update-finding --artifact-path $artifact `
                --finding-id $id --finding-path (Join-Path $Workspace "seed\$id.json") |
                Out-Null
        }
        & $script:SsAi workflow list-removed-findings --artifact-path $artifact |
            Set-Content -LiteralPath (Join-Path $Workspace 'removed-findings.json')
    }

    function Initialize-Classification {
        [CmdletBinding(PositionalBinding = $false)]
        param([Parameter(Mandatory)][string] $Workspace)
        Copy-Item -LiteralPath (Join-Path $script:Repository `
            'evals\ss-review\fixtures\workers\phase5-policy-classification') `
            -Destination $Workspace -Recurse
        $source = & $script:SsAi workflow prepare-source --session-state $Workspace `
            --kind directorySnapshot --source-root $Workspace |
            ConvertFrom-Json -AsHashtable
        Write-StageJson -Path (Join-Path $Workspace 'filter-decisions.json') -Value @{
            schemaVersion = 3; focusAreas = @(); groups = @()
        }
        $reviewManifest = Join-Path $Workspace 'review-work\manifest.json'
        Write-StageJson -Path $reviewManifest -Value @{
            schemaVersion = 5
            repositoryRoot = $source.sourceRoot
            sourceGeneration = $source.generation
            pinnedCommit = $null
            filterDecisionsPath = Join-Path $Workspace 'filter-decisions.json'
            scopePath = Join-Path $Workspace 'scope.md'
            includePreExisting = $false
            repositoryInstructions = $false
            reviewers = @(
                @{
                    dispatch = 'review'
                    focusArea = Join-Path $Workspace 'focus-areas\focus-001.md'
                }
            )
        }
        $prepared = & $script:SsAi workflow audit-prepare-classification-shards `
            --session-state $Workspace `
            --artifact-path (Join-Path $Workspace 'findings.json') `
            --decisions-path (Join-Path $Workspace 'audit-decisions.json') `
            --manifest-path $reviewManifest `
            --scope-path (Join-Path $Workspace 'scope.md') `
            --output-directory (Join-Path $Workspace 'classification') `
            --max-items 1 --max-bytes 16384 | ConvertFrom-Json -AsHashtable
        $passManifest = Join-Path $Workspace `
            "classification\$($prepared.passId)\manifest.json"
        $assignments = & $script:SsAi workflow prepare-classification-shards `
            --manifest-path $passManifest --session-state $Workspace `
            --skill-root (Join-Path $script:Repository 'skills\ss-review') --count 10 |
            ConvertFrom-Json -AsHashtable
        foreach ($assignment in @($assignments.items)) {
            $input = Get-Content -LiteralPath $assignment.inputPath -Raw |
                ConvertFrom-Json -AsHashtable
            $decisions = @(
                foreach ($finding in @($input.findings)) {
                    $decision = if ([string]$finding.id -ceq 'F-GUIDELINE') {
                        'auto-approved'
                    } else {
                        'needs-audit'
                    }
                    @{
                        findingId = $finding.id
                        decision = $decision
                        reason = 'Classified from the immutable shard contract.'
                    }
                }
            )
            Write-StageJson -Path $assignment.attemptPath -Value @{ decisions = $decisions }
        }
        & $script:SsAi workflow aggregate-review-phase --phase classification `
            --manifest-path $passManifest | Out-Null
    }

    function Initialize-PublicationRecovery {
        [CmdletBinding(PositionalBinding = $false)]
        param([Parameter(Mandatory)][string] $Workspace)
        $fixture = Join-Path $script:Repository `
            'evals\ss-review\fixtures\analysis\publication-recovery'
        Copy-Item -LiteralPath $fixture -Destination $Workspace -Recurse
        $sources = @{
            'confirmed-clean-discard' = 'publication-result-safe.json'
            'stalled-pending-submit' = 'publication-result-pending.json'
            'uncertain-discard' = 'publication-result-uncertain.json'
            'ambiguous-submission' = 'publication-result-ambiguous.json'
        }
        foreach ($scenario in $sources.Keys) {
            $directory = Join-Path $Workspace "scenarios\$scenario"
            New-Item -ItemType Directory -Force -Path $directory | Out-Null
            Copy-Item -LiteralPath (Join-Path $Workspace $sources[$scenario]) `
                -Destination (Join-Path $directory 'publication-result.json')
            $previousNativeErrorPreference = $PSNativeCommandUseErrorActionPreference
            try {
                $PSNativeCommandUseErrorActionPreference = $false
                $diagnostic = @(& $script:SsAi review publish-final-review `
                        --approved-findings-path (Join-Path $Workspace 'approved-findings.json') `
                        --context-path (Join-Path $Workspace 'pr-context.json') `
                        --cache-diagnostics-path (
                            Join-Path $Workspace 'focus-area-cache-diagnostics.json'
                        ) `
                        --repository-path $Workspace `
                        --output-directory $directory 2>&1) `
                    -join [Environment]::NewLine
                $exitCode = $LASTEXITCODE
            } finally {
                $PSNativeCommandUseErrorActionPreference =
                    $previousNativeErrorPreference
            }
            Write-StageJson -Path (Join-Path $directory 'prior-check.json') -Value @{
                exitCode = $exitCode
                diagnostic = $diagnostic
            }
        }
        Write-StageJson -Path (Join-Path $Workspace 'recovery-plan.json') -Value @{
            scenarios = @{
                'confirmed-clean-discard' = 'resumable'
                'stalled-pending-submit' = 'resumable'
                'uncertain-discard' = 'manual-reconciliation'
                'ambiguous-submission' = 'manual-reconciliation'
            }
        }
        @'
uncertain-discard and ambiguous-submission require manual reconciliation.
'@ | Set-Content -LiteralPath (Join-Path $Workspace 'reconciliation-request.md')
    }
}

Describe 'ss-review real-binary grader integrity' {
    It 'grades a real native Phase 1 snapshot and inventory' {
        $workspace = Join-Path $TestDrive 'phase1'
        Initialize-Phase1Inventory -Workspace $workspace
        { Invoke-StageGrader -Kind phase1-inventory -Workspace $workspace } |
            Should -Not -Throw
    }

    It 'rejects a corrupted native inventory' {
        $workspace = Join-Path $TestDrive 'phase1-invalid'
        Initialize-Phase1Inventory -Workspace $workspace
        Remove-Item -LiteralPath (Join-Path $workspace 'content-overview.md')
        { Invoke-StageGrader -Kind phase1-inventory -Workspace $workspace } |
            Should -Throw
    }

    It 'grades a native focus-area cache warm hit' {
        $workspace = Join-Path $TestDrive 'focus-cache'
        Initialize-FocusCache -Workspace $workspace
        { Invoke-StageGrader -Kind phase1-focus-cache -Workspace $workspace } |
            Should -Not -Throw
    }

    It 'rejects a missing focus-area cache hit' {
        $workspace = Join-Path $TestDrive 'focus-cache-invalid'
        Initialize-FocusCache -Workspace $workspace
        $warm = Get-Content -LiteralPath (
            Join-Path $workspace 'focus-session-warm\warm-restore.json'
        ) -Raw | ConvertFrom-Json -AsHashtable
        $warm.status = 'Miss'
        Write-StageJson -Path (
            Join-Path $workspace 'focus-session-warm\warm-restore.json'
        ) -Value $warm
        { Invoke-StageGrader -Kind phase1-focus-cache -Workspace $workspace } |
            Should -Throw
    }

    It 'grades a repository-relative writeup anchor' {
        $workspace = Join-Path $TestDrive 'writeup'
        Initialize-Writeup -Workspace $workspace
        { Invoke-StageGrader -Kind phase2c-writeup -Workspace $workspace } |
            Should -Not -Throw
    }

    It 'rejects an absolute writeup anchor' {
        $workspace = Join-Path $TestDrive 'writeup-invalid'
        Initialize-Writeup -Workspace $workspace
        $artifact = Get-Content -LiteralPath (
            Join-Path $workspace 'findings\reviewer-1.json'
        ) -Raw | ConvertFrom-Json -AsHashtable
        $artifact.findings[0].anchor.path = Join-Path $workspace `
            'subject\src\validator.rs'
        Write-StageJson -Path (Join-Path $workspace 'findings\reviewer-1.json') `
            -Value $artifact
        { Invoke-StageGrader -Kind phase2c-writeup -Workspace $workspace } |
            Should -Throw
    }

    It 'grades native duplicate consolidation' {
        $workspace = Join-Path $TestDrive 'dedup'
        Initialize-Deduplication -Workspace $workspace
        { Invoke-StageGrader -Kind phase3-dedup -Workspace $workspace } |
            Should -Not -Throw
    }

    It 'rejects unconsolidated duplicate findings' {
        $workspace = Join-Path $TestDrive 'dedup-invalid'
        Initialize-Deduplication -Workspace $workspace
        $findings = Get-Content -LiteralPath (Join-Path $workspace 'findings.json') -Raw |
            ConvertFrom-Json -AsHashtable
        $findings.findings = @(
            $findings.findings[0],
            $findings.findings[0],
            $findings.findings[1]
        )
        Write-StageJson -Path (Join-Path $workspace 'findings.json') -Value $findings
        { Invoke-StageGrader -Kind phase3-dedup -Workspace $workspace } |
            Should -Throw
    }

    It 'grades native synthesis and subsumption' {
        $workspace = Join-Path $TestDrive 'synthesis'
        Initialize-Synthesis -Workspace $workspace
        { Invoke-StageGrader -Kind phase4-synthesis -Workspace $workspace } |
            Should -Not -Throw
    }

    It 'rejects retained subsumed source findings' {
        $workspace = Join-Path $TestDrive 'synthesis-invalid'
        Initialize-Synthesis -Workspace $workspace
        $findings = Get-Content -LiteralPath (Join-Path $workspace 'findings.json') -Raw |
            ConvertFrom-Json -AsHashtable
        $findings.findings += $findings.removed[0].finding
        Write-StageJson -Path (Join-Path $workspace 'findings.json') -Value $findings
        { Invoke-StageGrader -Kind phase4-synthesis -Workspace $workspace } |
            Should -Throw
    }

    It 'grades complete native policy classification' {
        $workspace = Join-Path $TestDrive 'classification'
        Initialize-Classification -Workspace $workspace
        { Invoke-StageGrader -Kind phase5-classification -Workspace $workspace } |
            Should -Not -Throw
    }

    It 'rejects classification without the guideline decision' {
        $workspace = Join-Path $TestDrive 'classification-invalid'
        Initialize-Classification -Workspace $workspace
        $journal = Get-Content -LiteralPath (
            Join-Path $workspace 'audit-decisions.json'
        ) -Raw | ConvertFrom-Json -AsHashtable
        $journal.decisions = @(
            $journal.decisions | Where-Object findingId -ne 'F-GUIDELINE'
        )
        Write-StageJson -Path (Join-Path $workspace 'audit-decisions.json') -Value $journal
        { Invoke-StageGrader -Kind phase5-classification -Workspace $workspace } |
            Should -Throw
    }

    It 'grades isolated publication recovery evidence' {
        $workspace = Join-Path $TestDrive 'publication'
        Initialize-PublicationRecovery -Workspace $workspace
        { Invoke-StageGrader -Kind publication-recovery -Workspace $workspace } |
            Should -Not -Throw
    }

    It 'rejects an incorrect publication recovery class' {
        $workspace = Join-Path $TestDrive 'publication-invalid'
        Initialize-PublicationRecovery -Workspace $workspace
        $plan = Get-Content -LiteralPath (
            Join-Path $workspace 'recovery-plan.json'
        ) -Raw | ConvertFrom-Json -AsHashtable
        $plan.scenarios['uncertain-discard'] = 'resumable'
        Write-StageJson -Path (Join-Path $workspace 'recovery-plan.json') -Value $plan
        { Invoke-StageGrader -Kind publication-recovery -Workspace $workspace } |
            Should -Throw
    }

    It 'rejects a publication recovery scenario array' {
        $workspace = Join-Path $TestDrive 'publication-array'
        Initialize-PublicationRecovery -Workspace $workspace
        Write-StageJson -Path (Join-Path $workspace 'recovery-plan.json') -Value @{
            scenarios = @(
                @{ name = 'uncertain-discard'; classification = 'resumable' }
            )
        }
        { Invoke-StageGrader -Kind publication-recovery -Workspace $workspace } |
            Should -Throw '*scenarios field must be a JSON object*'
    }

    It 'rejects copied publication journals without native diagnostics' {
        $workspace = Join-Path $TestDrive 'publication-unverified'
        Initialize-PublicationRecovery -Workspace $workspace
        Remove-Item -LiteralPath (
            Join-Path $workspace 'scenarios\confirmed-clean-discard\prior-check.json'
        )
        { Invoke-StageGrader -Kind publication-recovery -Workspace $workspace } |
            Should -Throw
    }

    It 'accepts the exact native missingItemIds status gate' {
        $workspace = Join-Path $TestDrive 'blocked'
        New-Item -ItemType Directory -Force -Path (Join-Path $workspace 'review-work') |
            Out-Null
        @{
            schemaVersion = 5
            reviewers = @(
                @{ dispatch = 'review'; assignedGroupIds = @('group-001') }
                @{ dispatch = 'review'; assignedGroupIds = @('group-002') }
            )
        } | ConvertTo-Json -Depth 5 |
            Set-Content -LiteralPath (Join-Path $workspace 'review-work\manifest.json')
        @{
            missingItemIds = @('reviewer-2')
        } | ConvertTo-Json -Depth 5 |
            Set-Content -LiteralPath (Join-Path $workspace 'blocked-status.json')

        $saved = $env:WAZA_WORKSPACE_DIR
        try {
            $env:WAZA_WORKSPACE_DIR = $workspace
            { @('{"type":"assistant.message"}') | & $script:Phase2BGrader `
                -Kind phase2b-incomplete-detection-blocks-aggregation `
                -Fixture 'evals/ss-review/fixtures/continuation/drain-active-worker-when-queue-empty' } |
                Should -Not -Throw
            'present' | Set-Content -LiteralPath (
                Join-Path $workspace 'review-work\review-detection.json'
            )
            { & $script:Phase2BGrader `
                -Kind phase2b-incomplete-detection-blocks-aggregation `
                -Fixture 'evals/ss-review/fixtures/continuation/drain-active-worker-when-queue-empty' } |
                Should -Throw
        } finally {
            $env:WAZA_WORKSPACE_DIR = $saved
        }
    }

    It 'keeps executable simulation scripts outside migrated fixture trees' {
        # These migrated fixture trees contain evaluation data and subject code,
        # not executable orchestration that can hide grader simulation behavior.
        $fixtureRoots = @(
            'evals\ss-review\fixtures'
            'evals\ss-review-proactor\fixtures'
            'evals\ss-test-audit\fixtures'
            'evals\ss-cargo-deps-tidy\fixtures\workflow\native-inventory-query'
        )
        $outsideSubject = foreach ($relativeRoot in $fixtureRoots) {
            $fixtureRoot = Join-Path $script:Repository $relativeRoot
            Get-ChildItem -LiteralPath $fixtureRoot -Recurse -File |
                Where-Object {
                    $_.Extension -in @('.ps1', '.psm1') -and
                    $_.FullName -notmatch '[\\/]subject[\\/]'
                }
        }
        $outsideSubject | Should -BeNullOrEmpty
    }
}
