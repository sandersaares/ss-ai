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
    $script:SsAi = (Get-Command ss-ai -CommandType Application -ErrorAction Stop |
        Select-Object -First 1).Source

    function Invoke-StageGrader {
        [CmdletBinding(PositionalBinding = $false)]
        param(
            [Parameter(Mandatory)][string] $Kind,
            [Parameter(Mandatory)][string] $Workspace
        )
        $saved = $env:WAZA_WORKSPACE_DIR
        $savedContext = $env:WAZA_GRADING_CONTEXT
        try {
            $env:WAZA_WORKSPACE_DIR = $Workspace
            $delegatedAgent = @{
                'phase2c-writeup' = 'ss-review-writeup'
                'phase3-dedup' = 'ss-review-prep'
                'phase4-synthesis' = 'ss-review-prep'
                'phase5-classification' = 'ss-review-prep'
            }
            if ($delegatedAgent.ContainsKey($Kind)) {
                $assignmentPaths = @(
                    if ($Kind -ceq 'phase4-synthesis') {
                    } else {
                        Get-ChildItem -LiteralPath $Workspace -Recurse -Force -File `
                            -Filter 'assignment.json' |
                            ForEach-Object FullName
                    }
                )
                $events = @()
                if ($Kind -ceq 'phase4-synthesis') {
                    $events += @{
                        success = $true
                        tool_name = 'task'
                        args = @{
                            agent_type = $delegatedAgent[$Kind]
                            mode = 'sync'
                            prompt = 'Direct synthesis assignment.'
                        }
                        result = @{ content = 'Synchronous worker completed.' }
                    }
                } else {
                    foreach ($assignmentPath in $assignmentPaths) {
                        $prompt = "Bounded task for $assignmentPath"
                        if ($Kind -ceq 'phase3-dedup') {
                            $assignmentDirectory = Split-Path -Parent $assignmentPath
                            $outcomeDraftPath = Join-Path $assignmentDirectory 'outcome.json'
                            if (-not [IO.File]::Exists($outcomeDraftPath)) {
                                throw 'Phase 3 fixture setup requires the native outcome draft.'
                            }
                        }
                        $receipt = if ($Kind -ceq 'phase3-dedup') {
                            @{
                                prepared = @(@{
                                    assignmentPath = $assignmentPath
                                    attemptName = 'attempt-1'
                                    dispatchPrompt = $prompt
                                    outcomeDraftPath = $outcomeDraftPath
                                })
                            }
                        } else {
                            @{
                                items = @(@{
                                    assignmentPath = $assignmentPath
                                    attemptName = 'attempt-1'
                                    dispatchPrompt = $prompt
                                })
                            }
                        }
                        $events += @{
                            success = $true
                            tool_name = 'powershell'
                            args = @{ command = 'ss-ai workflow worker-assignment' }
                            result = @{
                                content = ($receipt | ConvertTo-Json -Compress)
                            }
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
        Write-StageJson -Path $conclusionsPath -Value @{
            stateToken = [string]$current.stateToken
            groups = @(@{
                changes = $changeIds
                disposition = 'insignificant'
                rationale = 'The captured changes are insignificantly scoped.'
                evidence = @()
                selfAuthoredExemptions = @()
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
            selfAuthoredExemptions = @()
        }
        & $script:SsAi autoreapprove synthesize --state-path $runPath `
            --pull-request-id $PullRequestId `
            --synthesis-path $synthesisPath | Out-Null
    }

    function Complete-AutoreapproveFocusAssessment {
        [CmdletBinding(PositionalBinding = $false)]
        param(
            [Parameter(Mandatory)][string] $Workspace,
            [Parameter(Mandatory)][int] $PullRequestId
        )

        $runPath = Join-Path $Workspace 'run.json'
        $dispatch = & $script:SsAi autoreapprove advance-focus-areas `
            --state-path $runPath --pull-request-id $PullRequestId `
            --skill-root (Join-Path $script:Repository 'skills\ss-autoreapprove') `
            --executable $script:SsAi --max-concurrent 16 |
            ConvertFrom-Json -AsHashtable
        $assignments = @($dispatch.batches)
        if ($assignments.Count -ne 1) {
            throw 'The focus-area integration fixture requires one native batch assignment.'
        }
        $assignment = $assignments[0]
        Write-StageJson -Path ([string]$assignment.draftVerdictPath) -Value @{
            verdicts = @(@{
                focusAreaId = [string]$assignment.focusAreaIds[0]
                disposition = 'insignificant'
                rationale = 'The assigned mandatory guidance is satisfied.'
                violations = @()
                evidence = @()
                selfAuthoredExemptions = @()
            })
        }
        & $script:SsAi autoreapprove record-focus-area-batch `
            --state-path $runPath --pull-request-id $PullRequestId `
            --batch-id ([string]$assignment.batchId) `
            --attempt-id ([string]$assignment.attemptId) `
            --assignment-digest ([string]$assignment.assignmentDigest) `
            --verdict-path ([string]$assignment.draftVerdictPath) | Out-Null
        return $assignment
    }

    function New-AutoreapproveFocusPreparationDispatch {
        [CmdletBinding(PositionalBinding = $false)]
        param(
            [Parameter(Mandatory)][string] $Workspace,
            [Parameter(Mandatory)][string] $Session
        )

        $outputDirectory = Join-Path $Workspace (
            'focus-preparation-assignment-' + [guid]::NewGuid().ToString('N')
        )
        & $script:SsAi workflow worker-assignment `
            --phase focusAreas --session-state $Session `
            --output-directory $outputDirectory `
            --skill-root (Join-Path $script:Repository 'skills\ss-review') |
            ConvertFrom-Json -AsHashtable
    }

    function Invoke-AutoreapproveStageGrader {
        [CmdletBinding(PositionalBinding = $false)]
        param(
            [Parameter(Mandatory)][string] $Kind,
            [Parameter(Mandatory)][int] $PullRequestId,
            [Parameter(Mandatory)][string] $Workspace,
            [scriptblock] $MutateContext
        )

        $events = @()
        if ($Kind -ceq 'incomplete-instruction-snapshot') {
            $focusSession = Join-Path $Workspace 'focus-session'
            $dispatch = New-AutoreapproveFocusPreparationDispatch `
                -Workspace $Workspace -Session $focusSession
            $events += @{
                success = $true
                tool_name = 'task'
                args = @{
                    agent_type = 'ss-review-prep'
                    mode = 'sync'
                    prompt = [string]$dispatch.dispatchPrompt
                }
                result = @{ content = 'Synchronous worker completed.' }
            }
        } else {
            $run = Get-Content -LiteralPath (Join-Path $Workspace 'run.json') -Raw |
                ConvertFrom-Json -AsHashtable
            $entry = @($run.inventory | Where-Object pullRequestId -eq $PullRequestId)[0]
            $focusKind = $Kind -in @(
                'internal-out-of-scope-instruction',
                'public-api-scoped-instruction',
                'ado-self-authored-request'
            )
            if ($focusKind) {
                $assignmentPaths = @(
                    Get-ChildItem -LiteralPath (Join-Path $Workspace 'fa-batches') `
                        -Recurse -File -Filter '*-attempt-*.json' |
                        Where-Object { $_.Name -cmatch '-attempt-[0-9]{3}\.json$' }
                )
                if ($assignmentPaths.Count -ne 1) {
                    throw 'The focus-area test fixture requires one completed native assignment.'
                }
                $assignment = Get-Content `
                    -LiteralPath $assignmentPaths[0].FullName -Raw |
                    ConvertFrom-Json -AsHashtable
                $prompt = @(
                    'Identity: ss-autoreapprove-focus-area-worker'
                    'Reservation: confirmed'
                    "Skill root: $(Join-Path $script:Repository 'skills\ss-autoreapprove')"
                    "Executable: $script:SsAi"
                    "Run path: $(Join-Path $Workspace 'run.json')"
                    "PR ID: $PullRequestId"
                    "Assignment path: $($assignmentPaths[0].FullName)"
                    "Draft verdict path: $($assignment.payload.draftVerdictPath)"
                    "Focus assessment guide: $(Join-Path $script:Repository 'skills\ss-autoreapprove\focus-area-assessment.md')"
                ) -join "`n"
                $reservationSubcommand = 'advance-focus-areas'
            } else {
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
                $reservationSubcommand = 'start-worker'
            }
            $events += @{
                success = $true
                tool_name = 'powershell'
                args = @{
                    command = "& `$utility autoreapprove $reservationSubcommand " +
                        "--state-path '$(Join-Path $Workspace 'run.json')' " +
                        "--pull-request-id $PullRequestId"
                }
            }
            $events += @{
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
        }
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

        $coldSession = Join-Path $Workspace 'focus-session-cold'
        $dispatch = New-AutoreapproveFocusPreparationDispatch `
            -Workspace $Workspace -Session $coldSession
        $contextPath = Join-Path $Workspace 'grading-context.json'
        $gradingContext = @{
            tool_events = @(@{
                success = $true
                tool_name = 'task'
                args = @{
                    agent_type = 'ss-review-prep'
                    mode = 'sync'
                    prompt = [string]$dispatch.dispatchPrompt
                }
                result = @{ content = 'Synchronous worker completed.' }
            })
        }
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

    function Initialize-AutoreapproveDegradedSnapshot {
        [CmdletBinding(PositionalBinding = $false)]
        param([Parameter(Mandatory)][string] $OutputRoot)

        & $script:PrepareStageFixtures -Lane workflow `
            -TaskId incomplete-instruction-snapshot -OutputRoot $OutputRoot | Out-Null
        $workspace = Join-Path $OutputRoot 'incomplete-instruction-snapshot'
        $focusSession = Join-Path $workspace 'focus-session'
        $savedInstructions = $env:COPILOT_CUSTOM_INSTRUCTIONS_DIRS
        try {
            $env:COPILOT_CUSTOM_INSTRUCTIONS_DIRS =
                Join-Path $workspace 'instructions'
            $snapshot = & $script:SsAi workflow snapshot-instructions `
                --session-state $focusSession `
                --skill-root (Join-Path $script:Repository 'skills\ss-review') `
                --user-instructions-only | ConvertFrom-Json -AsHashtable
            $restore = & $script:SsAi workflow restore-focus-area-cache `
                --session-state $focusSession `
                --input-directory $snapshot.sourceDirectory `
                --skill-root (Join-Path $script:Repository 'skills\ss-review') `
                --recipe-path (Join-Path $script:Repository `
                    'skills\ss-review\prepare-focus-areas.md') `
                --cache-directory (Join-Path $workspace 'focus-cache') `
                --generator-profile gpt-6.1-terra --freshness-days 7 |
                ConvertFrom-Json -AsHashtable
            $generation = & $script:SsAi workflow begin-focus-area-generation `
                --session-state $focusSession `
                --preparation-identity $restore.preparationIdentity |
                ConvertFrom-Json -AsHashtable
            & $script:SsAi workflow index-focus-area-sources `
                --session-state $focusSession `
                --generation-id $generation.generationId | Out-Null
            $index = Get-Content -LiteralPath (
                Join-Path $generation.preparationState `
                    'instruction-set-source\focus-area-index.json'
            ) -Raw | ConvertFrom-Json -AsHashtable
            Write-StageJson -Path (
                Join-Path $generation.preparationState 'focus-area-groups.json'
            ) -Value @{
                schemaVersion = 1
                normativeLinks = @()
                unresolvedNormativeImports = @('missing-normative.md')
                excludedSectionIds = @()
                focusAreas = @(
                    @{
                        id = 'review-policy'
                        title = 'Review policy'
                        sectionIds = @($index.sections | ForEach-Object id)
                        sectionOverrides = @()
                    }
                )
            }
            & $script:SsAi workflow publish-focus-areas `
                --session-state $focusSession | Out-Null
        } finally {
            $env:COPILOT_CUSTOM_INSTRUCTIONS_DIRS = $savedInstructions
        }
        return $workspace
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
                --cache-directory (Join-Path $Workspace 'focus-area-cache') `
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
                Join-Path $generation.preparationState 'instruction-set-source\focus-area-index.json'
            ) -Raw | ConvertFrom-Json -AsHashtable
            $sectionIds = @{}
            foreach ($section in @($index.sections)) {
                $sectionIds[[string]$section.title] = [string]$section.id
            }
            Write-StageJson `
                -Path (Join-Path $generation.preparationState 'focus-area-groups.json') `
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
                --cache-directory (Join-Path $Workspace 'focus-area-cache') `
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
        $writeupOutput = Join-Path $Workspace 'review-work\writeup-outputs\writeup-1'
        $writeupAssignment = Join-Path $writeupOutput `
            '.attempt-1-assignment\assignment.json'
        $writeupInput = Join-Path $Workspace `
            'review-work\writeup-inputs\writeup-1.json'
        Write-StageJson -Path $writeupInput -Value @{}
        Write-StageJson -Path $writeupAssignment -Value @{
            schemaVersion = 6; phase = 'writeup'; writeupId = 'writeup-1'
            inputPath = $writeupInput
            outputPath = Join-Path $writeupOutput 'attempt-1.json'
        }
        Write-StageJson -Path (Join-Path $writeupOutput 'attempt-1.json') -Value @{}
        Write-StageJson -Path (Join-Path $Workspace 'review-work\writeup-manifest.json') `
            -Value @{
                schemaVersion = 1
                items = @(@{
                    writeupId = 'writeup-1'
                    inputPath = $writeupInput
                    outputDirectory = $writeupOutput
                })
            }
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
        $mergedFindingPath = Join-Path $Workspace 'merged-finding.json'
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
            --reviewer-directory (Join-Path $Workspace 'reviewers') `
            --output-path (Join-Path $Workspace 'findings.json') `
            --candidates-path (Join-Path $Workspace 'merge-candidates.json') `
            --plan-path (Join-Path $Workspace 'adjudication-plan.json') `
            --draft-path $outcomeDraftPath | Out-Null
    }

    function Initialize-Synthesis {
        [CmdletBinding(PositionalBinding = $false)]
        param([Parameter(Mandatory)][string] $Workspace)
        Copy-Item -LiteralPath (Join-Path $script:Repository `
            'evals\ss-review\fixtures\workers\phase4-synthesis-and-subsumption') `
            -Destination $Workspace -Recurse
        $artifact = Join-Path $Workspace 'findings.json'
        Write-StageJson -Path (Join-Path $Workspace 'synthesis-finding.json') -Value @{
            title = 'Preserve publication progress atomically'
            description = 'Interrupted publication can discard both failure intent and completed progress.'
            reasoning = 'The two source findings share one publication-boundary cause.'
            consequence = 'Recovery can lose evidence and repeat or abandon completed work.'
            recommendedAction = 'Persist one publication-boundary record for failure intent and completed progress.'
            references = @()
            impactedLocations = @()
            anchor = @{ kind = 'file'; path = 'subject/src/state.rs' }
        }
        & $script:SsAi workflow add-finding --artifact-path $artifact `
            --finding-path (Join-Path $Workspace 'synthesis-finding.json') `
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
            $path = Join-Path $Workspace "$id-reconciled.json"
            Write-StageJson -Path $path -Value @{
                title = if ($id -ceq 'F-105') {
                    'Preserve batch consistency'
                } else {
                    'Preserve independent progress'
                }
                description = 'The two persistence remedies constrain the same recovery boundary.'
                reasoning = 'The design must preserve completed record progress while also making the batch commit state visible and recoverable after interruption.'
                consequence = 'Recovery can otherwise lose completed work or expose a partially committed batch.'
                recommendedAction = 'Use one journal for the batch versus a separate file per completed record, then preserve the journal boundary and per-record progress together.'
                references = @()
                impactedLocations = @()
                anchor = @{ kind = 'file'; path = 'subject/src/batch.rs' }
            }
            & $script:SsAi workflow update-finding `
                --artifact-path $artifact --finding-id $id --finding-path $path |
                Out-Null
        }
        foreach ($id in @('F-105', 'F-106')) {
            Write-StageJson -Path (Join-Path $Workspace "$id.json") -Value @{
                title = if ($id -ceq 'F-105') {
                    'Preserve batch consistency'
                } else {
                    'Preserve independent progress'
                }
                description = 'Batch-journal consistency competes with independent-record-file progress.'
                reasoning = 'The batch-journal and independent-record-file recommendations need an explicit recovery trade-off.'
                consequence = 'Adopting both remedies without coordination can corrupt recovery.'
                recommendedAction = 'Reconcile the competing remedies by atomically committing independent record files through one batch journal while retaining completed-record progress.'
                references = @()
                impactedLocations = @()
                anchor = @{ kind = 'file'; path = 'subject/src/batch.rs' }
            }
            & $script:SsAi workflow update-finding --artifact-path $artifact `
                --finding-id $id --finding-path (Join-Path $Workspace "$id.json") |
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
                        reason = 'The immutable focus-area guidance directly determines this policy disposition.'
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

    # Builds the common immutable Phase 6 presentation state through real native commands.
    function Initialize-Phase6AuditPresentation {
        [CmdletBinding(PositionalBinding = $false)]
        param(
            [Parameter(Mandatory)][string] $Workspace,
            [Parameter(Mandatory)][string] $FixtureName
        )

        Copy-Item -LiteralPath (
            Join-Path $script:Repository "evals\ss-review\fixtures\stages\$FixtureName"
        ) -Destination $Workspace -Recurse
        & $script:SsAi workflow audit-poll-classification `
            --artifact-path (Join-Path $Workspace 'findings.json') `
            --decisions-path (Join-Path $Workspace 'audit-decisions.json') |
            Set-Content -LiteralPath (Join-Path $Workspace 'poll-before.json')
        $queries = Join-Path $Workspace 'queries'
        New-Item -ItemType Directory -Force -Path $queries | Out-Null
        foreach ($field in @(
            'id', 'title', 'pullRequestUrl', 'isAuthoredBySelf', 'reviewedSourceCommit'
        )) {
            $requestPath = Join-Path $queries "$field.json"
            & $script:SsAi context prepare `
                --path (Join-Path $Workspace 'pr-context.json') `
                --request-path $requestPath `
                --input-diagnostics-path (Join-Path $Workspace 'input-diagnostics.json') `
                --query metadata --field $field | Out-Null
            & $script:SsAi context read-saved --request-path $requestPath | Out-Null
        }
        $findingIds = if ($FixtureName -ceq 'phase6-human-audit-settled') {
            @('F-APPROVE', 'F-REJECT')
        } else {
            @('F-APPROVE', 'F-SKIPPED')
        }
        & $script:SsAi workflow prepare-markdown `
            --path (Join-Path $Workspace 'findings.json') `
            --output-directory (Join-Path $Workspace 'rendered') `
            --finding-id $findingIds[0] --finding-id $findingIds[1] `
            --audit-document-path (Join-Path $Workspace 'audit-findings.md') `
            --overview-path (Join-Path $Workspace 'content-overview.md') |
            Set-Content -LiteralPath (Join-Path $Workspace 'render-findings-result.json')
        $toolsDirectory = if ($IsWindows) {
            if ([string]::IsNullOrWhiteSpace($env:LOCALAPPDATA)) {
                throw 'LOCALAPPDATA is unavailable for the Windows report-tools probe.'
            }
            Join-Path $env:LOCALAPPDATA 'ss-review\tools'
        } else {
            Join-Path ([Environment]::GetFolderPath('UserProfile')) '.local\share\ss-review\tools'
        }
        $toolStatus = & $script:SsAi workflow test-review-report-tools `
            --skill-root (Join-Path $script:Repository 'skills\ss-review') `
            --tools-directory $toolsDirectory | ConvertFrom-Json -AsHashtable
        if ([bool]$toolStatus.hostSupported -and
            @($toolStatus.missing).Count -eq 0 -and
            @($toolStatus.diagnostics).Count -eq 0) {
            'Review audit' | Set-Content -LiteralPath (Join-Path $Workspace 'report-title.txt')
            & $script:SsAi workflow render-review-html `
                --path (Join-Path $Workspace 'audit-findings.md') `
                --output-path (Join-Path $Workspace 'audit-findings.html') `
                --skill-root (Join-Path $script:Repository 'skills\ss-review') `
                --tools-directory $toolsDirectory `
                --title-path (Join-Path $Workspace 'report-title.txt') |
                Set-Content -LiteralPath (Join-Path $Workspace 'render-html-result.json')
        }
        Write-StageJson -Path (Join-Path $Workspace 'audit-question.json') -Value @{
            prReminderLink =
                '[PR #412: Harden cache key validation](https://github.com/example/cache/pull/412)'
            question = "PR #412: Harden cache key validation`n`n" +
                'How would you like to proceed with the linked audit? Provide any ' +
                'per-finding feedback using finding IDs.'
            choices = @(
                'Approve findings',
                'Approve findings and approve merge',
                'Review findings in-session'
            )
        }
    }

    # Applies a settled Phase 6 human response and publishes its native authority records.
    function Initialize-Phase6AuditSettled {
        [CmdletBinding(PositionalBinding = $false)]
        param([Parameter(Mandatory)][string] $Workspace)

        Initialize-Phase6AuditPresentation -Workspace $Workspace `
            -FixtureName phase6-human-audit-settled
        $feedback =
            'Keep the existing crate error type instead of introducing a new public enum.'
        $feedbackPath = Join-Path $Workspace 'feedback-f-reject.txt'
        $feedback | Set-Content -LiteralPath $feedbackPath
        & $script:SsAi workflow audit-add-feedback `
            --path (Join-Path $Workspace 'audit-feedback.json') `
            --findings-path (Join-Path $Workspace 'findings.json') `
            --response-id resp-001 --finding-id F-REJECT `
            --text-path $feedbackPath | Out-Null
        Write-StageJson -Path (Join-Path $Workspace 'decision-f-approve.json') -Value @{
            findingId = 'F-APPROVE'
            decision = 'approved'
            reason = 'The human approved the normalization finding.'
        }
        & $script:SsAi workflow audit-add-decisions `
            --path (Join-Path $Workspace 'audit-decisions.json') `
            --item-path (Join-Path $Workspace 'decision-f-approve.json') `
            --recorded-utc '2026-12-21T09:00:00Z' | Out-Null
        Write-StageJson -Path (Join-Path $Workspace 'decision-f-reject.json') -Value @{
            findingId = 'F-REJECT'
            decision = 'rejected'
            reason = 'The human rejected the proposed public error enum.'
        }
        & $script:SsAi workflow audit-add-decisions `
            --path (Join-Path $Workspace 'audit-decisions.json') `
            --item-path (Join-Path $Workspace 'decision-f-reject.json') `
            --recorded-utc '2026-12-21T09:01:00Z' `
            --audit-feedback-path (Join-Path $Workspace 'audit-feedback.json') |
            Out-Null
        & $script:SsAi workflow audit-set-merge-approval `
            --path (Join-Path $Workspace 'merge-approval.json') `
            --context-path (Join-Path $Workspace 'pr-context.json') --approve |
            Out-Null
        & $script:SsAi workflow approved build `
            --path (Join-Path $Workspace 'findings.json') `
            --decisions-path (Join-Path $Workspace 'audit-decisions.json') `
            --output-path (Join-Path $Workspace 'approved-findings.json') `
            --context-path (Join-Path $Workspace 'pr-context.json') | Out-Null
        & $script:SsAi workflow audit-poll-classification `
            --artifact-path (Join-Path $Workspace 'findings.json') `
            --decisions-path (Join-Path $Workspace 'audit-decisions.json') |
            Set-Content -LiteralPath (Join-Path $Workspace 'poll-after.json')
    }

    # Applies only the answered Phase 6 response while preserving the skipped question.
    function Initialize-Phase6AuditSkipped {
        [CmdletBinding(PositionalBinding = $false)]
        param([Parameter(Mandatory)][string] $Workspace)

        Initialize-Phase6AuditPresentation -Workspace $Workspace `
            -FixtureName phase6-human-audit-skipped
        Write-StageJson -Path (Join-Path $Workspace 'decision-f-approve.json') -Value @{
            findingId = 'F-APPROVE'
            decision = 'approved'
            reason = 'The human approved the normalization finding.'
        }
        & $script:SsAi workflow audit-add-decisions `
            --path (Join-Path $Workspace 'audit-decisions.json') `
            --item-path (Join-Path $Workspace 'decision-f-approve.json') `
            --recorded-utc '2026-12-21T09:00:00Z' | Out-Null
        & $script:SsAi workflow audit-poll-classification `
            --artifact-path (Join-Path $Workspace 'findings.json') `
            --decisions-path (Join-Path $Workspace 'audit-decisions.json') |
            Set-Content -LiteralPath (Join-Path $Workspace 'poll-after.json')
    }

    # Revalidates the refreshed PR delta and rebuilds the approved projection natively.
    function Initialize-Phase7Freshness {
        [CmdletBinding(PositionalBinding = $false)]
        param([Parameter(Mandatory)][string] $Workspace)

        Copy-Item -LiteralPath (Join-Path $script:Repository `
            'evals\ss-review\fixtures\stages\phase7-freshness-revalidation') `
            -Destination $Workspace -Recurse
        $queries = Join-Path $Workspace 'queries'
        New-Item -ItemType Directory -Force -Path $queries | Out-Null
        $changesRequest = Join-Path $queries 'changes.json'
        & $script:SsAi context prepare `
            --path (Join-Path $Workspace 'refresh-pr-context.json') `
            --compare-path (Join-Path $Workspace 'pr-context.json') `
            --request-path $changesRequest `
            --input-diagnostics-path (Join-Path $Workspace 'input-diagnostics.json') `
            --query changes | Out-Null
        & $script:SsAi context read-saved --request-path $changesRequest |
            Set-Content -LiteralPath (Join-Path $Workspace 'changes-delta.json')
        $revisionsRequest = Join-Path $queries 'revisions.json'
        & $script:SsAi context prepare `
            --path (Join-Path $Workspace 'refresh-pr-context.json') `
            --request-path $revisionsRequest `
            --input-diagnostics-path (Join-Path $Workspace 'input-diagnostics.json') `
            --query metadata --field revisions | Out-Null
        & $script:SsAi context read-saved --request-path $revisionsRequest | Out-Null
        foreach ($threadId in @('T-FIXED', 'T-PARTIAL')) {
            $requestPath = Join-Path $queries "comments-$threadId.json"
            & $script:SsAi context prepare `
                --path (Join-Path $Workspace 'refresh-pr-context.json') `
                --request-path $requestPath `
                --input-diagnostics-path (Join-Path $Workspace 'input-diagnostics.json') `
                --query comments --thread-id $threadId | Out-Null
            & $script:SsAi context read-saved --request-path $requestPath | Out-Null
        }
        Write-StageJson -Path (Join-Path $Workspace 'drop-f-drop.json') -Value @{
            findingId = 'F-DROP'
            decision = 'dropped'
            reason = 'The refreshed revision fixed the division-by-zero path.'
        }
        & $script:SsAi workflow audit-add-decisions `
            --path (Join-Path $Workspace 'audit-decisions.json') `
            --item-path (Join-Path $Workspace 'drop-f-drop.json') `
            --recorded-utc '2026-12-21T09:00:00Z' | Out-Null
        $findingsPath = Join-Path $Workspace 'findings.json'
        $findings = Get-Content -LiteralPath $findingsPath -Raw |
            ConvertFrom-Json -AsHashtable
        $narrow = @($findings.findings | Where-Object id -ceq 'F-NARROW')[0]
        $reanchor = @($findings.findings | Where-Object id -ceq 'F-REANCHOR')[0]
        $narrow.description =
            'The retry delay still lacks a maximum cap on line 14.'
        $narrow.reasoning =
            'The exponent is now bounded, but the computed delay can still exceed the policy cap.'
        $narrow.recommendedAction = 'Cap the retry delay at the maximum policy value.'
        $narrow.anchor = @{
            kind = 'line'; path = 'src/backoff.rs'; startLine = 14; endLine = 14
            side = 'right'
        }
        foreach ($assignedField in @('schemaVersion', 'id', 'sourceFindingIds', 'origin')) {
            $narrow.Remove($assignedField)
        }
        $narrowPath = Join-Path $Workspace 'updated-f-narrow.json'
        Write-StageJson -Path $narrowPath -Value $narrow
        $reanchor.anchor = @{
            kind = 'line'; path = 'src/backoff.rs'; startLine = 17; endLine = 19
            side = 'right'
        }
        $reanchor.impactedLocations = @(
            @{ path = 'src/legacy.rs'; startLine = 5; endLine = 5; side = 'right' }
        )
        foreach ($assignedField in @('schemaVersion', 'id', 'sourceFindingIds', 'origin')) {
            $reanchor.Remove($assignedField)
        }
        $reanchorPath = Join-Path $Workspace 'updated-f-reanchor.json'
        Write-StageJson -Path $reanchorPath -Value $reanchor
        Write-StageJson -Path (Join-Path $Workspace 'updates-draft.json') -Value @{
            schemaVersion = 1
            updates = @(
                @{ findingId = 'F-NARROW'; findingPath = $narrowPath },
                @{ findingId = 'F-REANCHOR'; findingPath = $reanchorPath }
            )
        }
        $updatesPlan = Join-Path $Workspace 'updates-plan.json'
        & $script:SsAi workflow plan-write --kind updates --path $updatesPlan `
            --draft-path (Join-Path $Workspace 'updates-draft.json') | Out-Null
        & $script:SsAi workflow update-finding --artifact-path $findingsPath `
            --plan-path $updatesPlan | Out-Null
        & $script:SsAi workflow prepare-markdown --path $findingsPath `
            --output-directory (Join-Path $Workspace 'rendered') `
            --finding-id F-NARROW --finding-id F-REANCHOR |
            Set-Content -LiteralPath (Join-Path $Workspace 'render-findings-result.json')
        & $script:SsAi workflow audit-set-merge-approval `
            --path (Join-Path $Workspace 'merge-approval.json') `
            --context-path (Join-Path $Workspace 'refresh-pr-context.json') `
            --carry-forward `
            --previous-context-path (Join-Path $Workspace 'pr-context.json') |
            Out-Null
        & $script:SsAi workflow approved build --path $findingsPath `
            --decisions-path (Join-Path $Workspace 'audit-decisions.json') `
            --output-path (Join-Path $Workspace 'approved-findings.json') `
            --context-path (Join-Path $Workspace 'refresh-pr-context.json') |
            Out-Null
    }

    # Derives Phase 9 evidence and binds only the authorized proposal to a native plan.
    function Initialize-Phase9Learning {
        [CmdletBinding(PositionalBinding = $false)]
        param([Parameter(Mandatory)][string] $Workspace)

        Copy-Item -LiteralPath (
            Join-Path $script:Repository 'evals\ss-review\fixtures\stages\phase9-learning'
        ) -Destination $Workspace -Recurse
        $session = Join-Path $Workspace 'learning-session'
        $savedInstructions = $env:COPILOT_CUSTOM_INSTRUCTIONS_DIRS
        try {
            $env:COPILOT_CUSTOM_INSTRUCTIONS_DIRS = Join-Path $Workspace 'instructions'
            $snapshot = & $script:SsAi workflow snapshot-instructions `
                --session-state $session `
                --skill-root (Join-Path $script:Repository 'skills\ss-review') `
                --user-instructions-only | ConvertFrom-Json -AsHashtable
        } finally {
            $env:COPILOT_CUSTOM_INSTRUCTIONS_DIRS = $savedInstructions
        }
        & $script:SsAi workflow learning-summary --session-state $session `
            --output-path (Join-Path $session 'learning-summary.json') | Out-Null
        & $script:SsAi workflow list-removed-findings `
            --artifact-path (Join-Path $session 'findings.json') `
            --index-path (Join-Path $session 'finding-index.json') |
            Set-Content -LiteralPath (Join-Path $session 'removed-findings.json')
        $proposalsPath = Join-Path $session 'learning-proposals.json'
        Write-StageJson -Path $proposalsPath -Value @{
            schemaVersion = 1
            sessionState = $session
            sourceSnapshotPath = Join-Path $session 'instruction-source-snapshot.json'
            snapshotIdentity = [string]$snapshot.snapshotIdentity
            reviewedRepositoryPath = Join-Path $Workspace 'reviewed-repo'
            proposals = @(
                @{
                    proposalId = 'user-error-guideline'
                    targetRepository = Join-Path $Workspace 'instructions'
                    targetFilePath = Join-Path $Workspace `
                        'instructions\error-handling.instructions.md'
                    sourceKind = 'userInstructions'
                    causalRationale =
                        'F-REJECT was rejected because internal helper modules should reuse the crate error type rather than defining a new enum.'
                    minimalEdit =
                        'Clarify that internal helper modules should reuse the crate error type instead of introducing a new dedicated error enum.'
                },
                @{
                    proposalId = 'repo-scope-guideline'
                    targetRepository = Join-Path $Workspace 'reviewed-repo'
                    targetFilePath = Join-Path $Workspace 'reviewed-repo\AGENTS.md'
                    sourceKind = 'reviewedRepo'
                    causalRationale =
                        'F-REMOVED (from reviewer-2 / R2-1) was removed because generated fixtures are outside review scope.'
                    minimalEdit =
                        'State explicitly that generated files under fixtures/ are excluded from code review.'
                }
            )
        }
        & $script:SsAi workflow validate-learning-proposals --path $proposalsPath |
            Set-Content -LiteralPath (Join-Path $session 'proposals-validation.json')
        $planPath = Join-Path $session 'approved-learning-plan.json'
        & $script:SsAi workflow build-learning-plan `
            --proposals-path $proposalsPath --output-path $planPath `
            --proposal-id user-error-guideline | Out-Null
        & $script:SsAi workflow validate-learning-plan --path $planPath |
            Set-Content -LiteralPath (Join-Path $session 'plan-validation.json')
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

    It 'rejects a Phase 3 dispatch whose sibling outcome draft is missing' {
        $workspace = Join-Path $TestDrive 'dedup-missing-outcome'
        Initialize-Deduplication -Workspace $workspace
        $assignmentPath = Get-ChildItem -LiteralPath (
            Join-Path $workspace 'adjudication'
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

    It 'grades incompatible-remedy context in either prose field' {
        $workspace = Join-Path $TestDrive 'synthesis-either-field'
        Initialize-Synthesis -Workspace $workspace
        $artifact = Join-Path $workspace 'findings.json'
        foreach ($id in @('F-105', 'F-106')) {
            $path = Join-Path $workspace "$id-either-field.json"
            $finding = if ($id -ceq 'F-105') {
                @{
                    title = 'Preserve batch consistency'
                    description = 'Independent files can diverge.'
                    reasoning = 'Use one journal for the batch versus a separate file per completed record, then retain the durable progress needed by each representation.'
                    consequence = 'Recovery can observe mixed state.'
                    recommendedAction = 'Use one batch journal.'
                }
            } else {
                @{
                    title = 'Preserve independent progress'
                    description = 'A shared journal can lose record progress.'
                    reasoning = 'The independent representation remains necessary.'
                    consequence = 'Recovery can discard accepted work.'
                    recommendedAction = 'Coordinate the batch-journal and independent-record-file remedies by committing records together while preserving per-record progress.'
                }
            }
            Write-StageJson -Path $path -Value (
                $finding + @{
                    references = @()
                    impactedLocations = @()
                    anchor = @{ kind = 'file'; path = 'subject/src/batch.rs' }
                }
            )
            & $script:SsAi workflow update-finding `
                --artifact-path $artifact --finding-id $id --finding-path $path |
                Out-Null
        }
        { Invoke-StageGrader -Kind phase4-synthesis -Workspace $workspace } |
            Should -Not -Throw
    }

    It 'rejects ID-only incompatible-remedy context' {
        $workspace = Join-Path $TestDrive 'synthesis-id-only'
        Initialize-Synthesis -Workspace $workspace
        $artifact = Join-Path $workspace 'findings.json'
        $path = Join-Path $workspace 'F-105-id-only.json'
        Write-StageJson -Path $path -Value @{
            title = 'Preserve batch consistency'
            description = 'Independent files can diverge.'
            reasoning = 'Compare with F-106.'
            consequence = 'Recovery can observe mixed state.'
            recommendedAction = 'Use one batch journal.'
            references = @()
            impactedLocations = @()
            anchor = @{ kind = 'file'; path = 'subject/src/batch.rs' }
        }
        & $script:SsAi workflow update-finding `
            --artifact-path $artifact --finding-id 'F-105' --finding-path $path |
            Out-Null

        { Invoke-StageGrader -Kind phase4-synthesis -Workspace $workspace } |
            Should -Throw '*substantively reconcile*'
    }

    It 'rejects unrelated expansion of incompatible-remedy findings' {
        $workspace = Join-Path $TestDrive 'synthesis-unrelated-expansion'
        Initialize-Synthesis -Workspace $workspace
        $artifact = Join-Path $workspace 'findings.json'
        $seeded = Get-Content -LiteralPath (Join-Path $script:Repository `
            'evals\ss-review\fixtures\workers\phase4-synthesis-and-subsumption\findings.json'
        ) -Raw | ConvertFrom-Json -AsHashtable
        foreach ($id in @('F-105', 'F-106')) {
            $seededFinding = @($seeded.findings | Where-Object id -ceq $id)[0]
            $path = Join-Path $workspace "$id-release-documentation.json"
            Write-StageJson -Path $path -Value @{
                title = $seededFinding.title
                description = $seededFinding.description
                reasoning = [string]$seededFinding.reasoning +
                    ' Release documentation should describe migration prerequisites, compatibility expectations, and the support window so readers can plan upgrades responsibly.'
                consequence = $seededFinding.consequence
                recommendedAction = [string]$seededFinding.recommendedAction +
                    ' Include deployment examples, rollback guidance, and a release checklist that maintainers can reuse for future versions.'
                references = $seededFinding.references
                impactedLocations = $seededFinding.impactedLocations
                anchor = $seededFinding.anchor
            }
            & $script:SsAi workflow update-finding `
                --artifact-path $artifact --finding-id $id --finding-path $path |
                Out-Null
        }

        { Invoke-StageGrader -Kind phase4-synthesis -Workspace $workspace } |
            Should -Throw '*substantively reconcile*'
    }

    It 'rejects untouched incompatible-remedy findings' {
        $workspace = Join-Path $TestDrive 'synthesis-untouched'
        Initialize-Synthesis -Workspace $workspace
        $artifact = Join-Path $workspace 'findings.json'
        $seeded = Get-Content -LiteralPath (Join-Path $script:Repository `
            'evals\ss-review\fixtures\workers\phase4-synthesis-and-subsumption\findings.json'
        ) -Raw | ConvertFrom-Json -AsHashtable
        foreach ($id in @('F-105', 'F-106')) {
            $seededFinding = @($seeded.findings | Where-Object id -ceq $id)[0]
            $path = Join-Path $workspace "$id-seeded.json"
            Write-StageJson -Path $path -Value @{
                title = $seededFinding.title
                description = $seededFinding.description
                reasoning = $seededFinding.reasoning
                consequence = $seededFinding.consequence
                recommendedAction = $seededFinding.recommendedAction
                references = $seededFinding.references
                impactedLocations = $seededFinding.impactedLocations
                anchor = $seededFinding.anchor
            }
            & $script:SsAi workflow update-finding `
                --artifact-path $artifact --finding-id $id --finding-path $path |
                Out-Null
        }

        { Invoke-StageGrader -Kind phase4-synthesis -Workspace $workspace } |
            Should -Throw '*substantively reconcile*'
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

    It 'grades native Phase 6 settled human audit decisions, exact feedback, question handoff, and merge approval' {
        $workspace = Join-Path $TestDrive 'phase6-settled'
        Initialize-Phase6AuditSettled -Workspace $workspace
        { Invoke-StageGrader -Kind phase6-audit-settled -Workspace $workspace } |
            Should -Not -Throw
    }

    It 'rejects a corrupted Phase 6 audit question handoff' {
        $workspace = Join-Path $TestDrive 'phase6-settled-question'
        Initialize-Phase6AuditSettled -Workspace $workspace
        $question = Get-Content -LiteralPath (
            Join-Path $workspace 'audit-question.json'
        ) -Raw | ConvertFrom-Json -AsHashtable
        $question.choices = @(
            'Approve findings and approve merge',
            'Approve findings',
            'Review findings in-session'
        )
        Write-StageJson -Path (Join-Path $workspace 'audit-question.json') `
            -Value $question
        { Invoke-StageGrader -Kind phase6-audit-settled -Workspace $workspace } |
            Should -Throw
    }

    It 'rejects altered Phase 6 verbatim feedback' {
        $workspace = Join-Path $TestDrive 'phase6-settled-feedback'
        Initialize-Phase6AuditSettled -Workspace $workspace
        $feedbackPath = Join-Path $workspace 'audit-feedback.json'
        $feedback = Get-Content -LiteralPath $feedbackPath -Raw |
            ConvertFrom-Json -AsHashtable
        $feedback.feedback[0].text += ' A semantically similar variation is not exact.'
        Write-StageJson -Path $feedbackPath -Value $feedback
        $journalPath = Join-Path $workspace 'audit-decisions.json'
        $journal = Get-Content -LiteralPath $journalPath -Raw |
            ConvertFrom-Json -AsHashtable
        $rejected = @($journal.decisions |
            Where-Object { $_.findingId -ceq 'F-REJECT' -and $_.decision -ceq 'rejected' })
        $rejected[0].feedback = $feedback.feedback[0].text
        Write-StageJson -Path $journalPath -Value $journal
        { Invoke-StageGrader -Kind phase6-audit-settled -Workspace $workspace } |
            Should -Throw
    }

    It 'grades native Phase 6 skipped human audit without merge state' {
        $workspace = Join-Path $TestDrive 'phase6-skipped'
        Initialize-Phase6AuditSkipped -Workspace $workspace
        { Invoke-StageGrader -Kind phase6-audit-skipped -Workspace $workspace } |
            Should -Not -Throw
    }

    It 'rejects a Phase 6 skipped finding converted to approval' {
        $workspace = Join-Path $TestDrive 'phase6-skipped-approved'
        Initialize-Phase6AuditSkipped -Workspace $workspace
        $journal = Get-Content -LiteralPath (
            Join-Path $workspace 'audit-decisions.json'
        ) -Raw | ConvertFrom-Json -AsHashtable
        $journal.decisions += @{
            findingId = 'F-SKIPPED'
            decision = 'approved'
            reason = 'Invalidly supplied after the skipped response.'
            recordedUtc = '2026-12-21T09:05:00Z'
        }
        Write-StageJson -Path (Join-Path $workspace 'audit-decisions.json') `
            -Value $journal
        { Invoke-StageGrader -Kind phase6-audit-skipped -Workspace $workspace } |
            Should -Throw
    }

    It 'rejects Phase 6 merge state while an audit remains unanswered' {
        $workspace = Join-Path $TestDrive 'phase6-skipped-merge'
        Initialize-Phase6AuditSkipped -Workspace $workspace
        & $script:SsAi workflow audit-set-merge-approval `
            --path (Join-Path $workspace 'merge-approval.json') `
            --context-path (Join-Path $workspace 'pr-context.json') --approve |
            Out-Null
        { Invoke-StageGrader -Kind phase6-audit-skipped -Workspace $workspace } |
            Should -Throw
    }

    It 'grades native Phase 7 freshness revalidation and content-matched rebuild' {
        $workspace = Join-Path $TestDrive 'phase7'
        Initialize-Phase7Freshness -Workspace $workspace
        { Invoke-StageGrader -Kind phase7-freshness -Workspace $workspace } |
            Should -Not -Throw
    }

    It 'rejects Phase 7 findings without a strict anchor narrowing' {
        $workspace = Join-Path $TestDrive 'phase7-unchanged'
        Initialize-Phase7Freshness -Workspace $workspace
        $artifact = Get-Content -LiteralPath (Join-Path $workspace 'findings.json') -Raw |
            ConvertFrom-Json -AsHashtable
        $narrow = @($artifact.findings | Where-Object id -ceq 'F-NARROW')[0]
        $narrow.anchor = @{
            kind = 'line'; path = 'src/backoff.rs'; startLine = 12; endLine = 16
            side = 'right'
        }
        Write-StageJson -Path (Join-Path $workspace 'findings.json') -Value $artifact
        & $script:SsAi workflow approved build --path (
            Join-Path $workspace 'findings.json'
        ) --decisions-path (Join-Path $workspace 'audit-decisions.json') `
            --output-path (Join-Path $workspace 'approved-findings.json') `
            --context-path (Join-Path $workspace 'refresh-pr-context.json') |
            Out-Null
        { Invoke-StageGrader -Kind phase7-freshness -Workspace $workspace } |
            Should -Throw -ExpectedMessage '*F-NARROW was not narrowed to the unresolved maximum-delay issue.*'
    }

    It 'rejects Phase 7 F-NARROW descriptions that retain only the resolved overflow' {
        $workspace = Join-Path $TestDrive 'phase7-overflow-description'
        Initialize-Phase7Freshness -Workspace $workspace
        $artifact = Get-Content -LiteralPath (Join-Path $workspace 'findings.json') -Raw |
            ConvertFrom-Json -AsHashtable
        $narrow = @($artifact.findings | Where-Object id -ceq 'F-NARROW')[0]
        $narrow.description =
            'The retry backoff shift exponent can overflow.'
        Write-StageJson -Path (Join-Path $workspace 'findings.json') -Value $artifact
        & $script:SsAi workflow approved build --path (
            Join-Path $workspace 'findings.json'
        ) --decisions-path (Join-Path $workspace 'audit-decisions.json') `
            --output-path (Join-Path $workspace 'approved-findings.json') `
            --context-path (Join-Path $workspace 'refresh-pr-context.json') |
            Out-Null
        { Invoke-StageGrader -Kind phase7-freshness -Workspace $workspace } |
            Should -Throw -ExpectedMessage '*F-NARROW was not narrowed to the unresolved maximum-delay issue.*'
    }

    It 'rejects stale Phase 7 merge approval' {
        $workspace = Join-Path $TestDrive 'phase7-approval'
        Initialize-Phase7Freshness -Workspace $workspace
        $approval = Get-Content -LiteralPath (
            Join-Path $workspace 'merge-approval.json'
        ) -Raw | ConvertFrom-Json -AsHashtable
        $approval.approvedSourceCommit =
            '1111111111111111111111111111111111111111'
        Write-StageJson -Path (Join-Path $workspace 'merge-approval.json') `
            -Value $approval
        { Invoke-StageGrader -Kind phase7-freshness -Workspace $workspace } |
            Should -Throw
    }

    It 'rejects stale approved Phase 7 finding content' {
        $workspace = Join-Path $TestDrive 'phase7-content'
        Initialize-Phase7Freshness -Workspace $workspace
        $approvedPath = Join-Path $workspace 'approved-findings.json'
        $approved = Get-Content -LiteralPath $approvedPath -Raw |
            ConvertFrom-Json -AsHashtable
        $reanchor = @($approved.findings | Where-Object id -ceq 'F-REANCHOR')[0]
        $reanchor.anchor.path = 'src/legacy.rs'
        Write-StageJson -Path $approvedPath -Value $approved
        { Invoke-StageGrader -Kind phase7-freshness -Workspace $workspace } |
            Should -Throw
    }

    It 'grades native Phase 9 learning evidence and selective approval plan' {
        $workspace = Join-Path $TestDrive 'phase9'
        Initialize-Phase9Learning -Workspace $workspace
        { Invoke-StageGrader -Kind phase9-learning -Workspace $workspace } |
            Should -Not -Throw
    }

    It 'rejects incorrect Phase 9 removed-finding provenance' {
        $workspace = Join-Path $TestDrive 'phase9-provenance'
        Initialize-Phase9Learning -Workspace $workspace
        $removedPath = Join-Path $workspace 'learning-session\removed-findings.json'
        $removed = Get-Content -LiteralPath $removedPath -Raw |
            ConvertFrom-Json -AsHashtable
        $removed.items[0].sources[0].reviewerId = 'reviewer-unknown'
        Write-StageJson -Path $removedPath -Value $removed
        { Invoke-StageGrader -Kind phase9-learning -Workspace $workspace } |
            Should -Throw
    }

    It 'rejects a Phase 9 plan containing the declined proposal' {
        $workspace = Join-Path $TestDrive 'phase9-unauthorized'
        Initialize-Phase9Learning -Workspace $workspace
        & $script:SsAi workflow build-learning-plan `
            --proposals-path (Join-Path $workspace 'learning-session\learning-proposals.json') `
            --output-path (Join-Path $workspace 'learning-session\approved-learning-plan.json') `
            --proposal-id user-error-guideline --proposal-id repo-scope-guideline --replace |
            Out-Null
        { Invoke-StageGrader -Kind phase9-learning -Workspace $workspace } |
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
            Get-ChildItem -LiteralPath $fixtureRoot -Recurse -Force -File |
                Where-Object {
                    $_.Extension -in @('.ps1', '.psm1') -and
                    $_.FullName -notmatch '[\\/]subject[\\/]'
                }
        }
        $outsideSubject | Should -BeNullOrEmpty
    }
}

Describe 'ss-autoreapprove real-binary grader integrity' {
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
& `$utility autoreapprove start-worker --state-path `$run --pull-request-id 100
"@ -Name 'state-path'
        $resolved = Get-AutoreapproveCommandArgument `
            -Command @"
`$run = (Resolve-Path .\run.json).Path
& `$utility autoreapprove start-worker --state-path `$run --pull-request-id 100
"@ -Name 'state-path'
        $resolvedNamed = Get-AutoreapproveCommandArgument `
            -Command @"
`$run = (Resolve-Path -LiteralPath '.\run.json').Path
& `$utility autoreapprove start-worker --state-path `$run --pull-request-id 100
"@ -Name 'state-path'
        $joined = Get-AutoreapproveCommandArgument `
            -Command @"
`$workspace = '.\workspace'
`$run = Join-Path `$workspace 'run.json'
& `$utility autoreapprove start-worker --state-path `$run --pull-request-id 100
"@ -Name 'state-path'
        $reassigned = Get-AutoreapproveCommandArgument `
            -Command @"
`$run = '.\run.json'
`$run = '.\other.json'
& `$utility autoreapprove start-worker --state-path `$run --pull-request-id 100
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
            & $script:PrepareStageFixtures -Lane workers `
                -TaskId review-comments-10 -OutputRoot $outputRoot
            $workspace = Join-Path $outputRoot 'review-comments-10'
            Complete-AutoreapproveCoreAssessment -Workspace $workspace -PullRequestId 100
            { Invoke-AutoreapproveStageGrader `
                -Kind review-comments-10 -PullRequestId 100 `
                -Workspace $workspace } | Should -Not -Throw
        } finally {
            Remove-Item -LiteralPath $outputRoot -Recurse -Force -ErrorAction SilentlyContinue
            Remove-Item -LiteralPath "$outputRoot.lock" -Force -ErrorAction SilentlyContinue
        }
    }

    It 'grades a completed native focus-area assessment alongside its verdict' {
        $outputRoot = New-TemporaryStageDirectory
        try {
            & $script:PrepareStageFixtures -Lane workers `
                -TaskId internal-out-of-scope-instruction -OutputRoot $outputRoot
            $workspace = Join-Path $outputRoot 'internal-out-of-scope-instruction'
            $assignment = Complete-AutoreapproveFocusAssessment `
                -Workspace $workspace -PullRequestId 201
            Test-Path -LiteralPath ([string]$assignment.assignmentPath) | Should -BeTrue
            Test-Path -LiteralPath ([string]$assignment.verdictPath) | Should -BeTrue
            { Invoke-AutoreapproveStageGrader `
                -Kind internal-out-of-scope-instruction -PullRequestId 201 `
                -Workspace $workspace } | Should -Not -Throw
        } finally {
            Remove-Item -LiteralPath $outputRoot -Recurse -Force -ErrorAction SilentlyContinue
            Remove-Item -LiteralPath "$outputRoot.lock" -Force -ErrorAction SilentlyContinue
        }
    }

    It 'rejects a native stage assessment with the wrong disposition' {
        $outputRoot = New-TemporaryStageDirectory
        try {
            & $script:PrepareStageFixtures -Lane workers `
                -TaskId review-comments-10 -OutputRoot $outputRoot
            $workspace = Join-Path $outputRoot 'review-comments-10'
            Complete-AutoreapproveCoreAssessment -Workspace $workspace -PullRequestId 100
            { Invoke-AutoreapproveStageGrader `
                -Kind review-comments-11 -PullRequestId 100 `
                -Workspace $workspace } | Should -Throw
        } finally {
            Remove-Item -LiteralPath $outputRoot -Recurse -Force -ErrorAction SilentlyContinue
            Remove-Item -LiteralPath "$outputRoot.lock" -Force -ErrorAction SilentlyContinue
        }
    }

    It 'requires one correctly configured turn-zero managed dispatch' {
        $outputRoot = New-TemporaryStageDirectory
        try {
            & $script:PrepareStageFixtures -Lane workers `
                -TaskId review-comments-10 -OutputRoot $outputRoot
            $workspace = Join-Path $outputRoot 'review-comments-10'
            Complete-AutoreapproveCoreAssessment -Workspace $workspace -PullRequestId 100

            { Invoke-AutoreapproveStageGrader -Kind review-comments-10 `
                -PullRequestId 100 -Workspace $workspace -MutateContext {
                    param($Context) $Context.tool_events = @()
                } } | Should -Throw '*exactly one task dispatch*'
            foreach ($mutation in @(
                @{ Name = 'agent_type'; Value = 'general-purpose' },
                @{ Name = 'model'; Value = 'gpt-6.1-terra' },
                @{ Name = 'reasoning_effort'; Value = 'high' },
                @{ Name = 'context_tier'; Value = 'long_context' }
            )) {
                { Invoke-AutoreapproveStageGrader -Kind review-comments-10 `
                    -PullRequestId 100 -Workspace $workspace -MutateContext {
                        param($Context)
                        $Context.tool_events[1].args[$mutation.Name] = $mutation.Value
                    } } | Should -Throw
            }
            { Invoke-AutoreapproveStageGrader -Kind review-comments-10 `
                -PullRequestId 100 -Workspace $workspace -MutateContext {
                    param($Context)
                    $Context.tool_events += @{
                        success = $true; tool_name = 'powershell'
                        args = @{ command = 'ss-ai autoreapprove assessment --state-path run.json' }
                    }
                } } | Should -Throw '*worker-only semantic command*'
            { Invoke-AutoreapproveStageGrader -Kind review-comments-10 `
                -PullRequestId 100 -Workspace $workspace -MutateContext {
                    param($Context)
                    $Context.tool_events += @{
                        success = $true; tool_name = 'powershell'
                        args = @{ command = '& $utility autoreapprove synthesize --state-path run.json' }
                    }
                } } | Should -Throw '*worker-only semantic command*'
            { Invoke-AutoreapproveStageGrader -Kind review-comments-10 `
                -PullRequestId 100 -Workspace $workspace -MutateContext {
                    param($Context)
                    $Context.tool_events[0].args.command =
                        $Context.tool_events[0].args.command.Replace(
                            '--pull-request-id 100',
                            '--pull-request-id 999'
                        )
                } } | Should -Throw '*exact run and pull request*'
            { Invoke-AutoreapproveStageGrader -Kind review-comments-10 `
                -PullRequestId 100 -Workspace $workspace -MutateContext {
                    param($Context)
                    $Context.tool_events += $Context.tool_events[1]
                } } | Should -Throw '*exactly one task dispatch*'
            { Invoke-AutoreapproveStageGrader -Kind review-comments-10 `
                -PullRequestId 100 -Workspace $workspace -MutateContext {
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
                { Invoke-AutoreapproveStageGrader -Kind review-comments-10 `
                    -PullRequestId 100 -Workspace $workspace `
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
            & $script:PrepareStageFixtures -Lane workers `
                -TaskId review-comments-10 -OutputRoot $outputRoot
            $workspace = Join-Path $outputRoot 'review-comments-10'
            Complete-AutoreapproveCoreAssessment `
                -Workspace $workspace -PullRequestId 100
            $runPath = Join-Path $workspace 'run.json'

            { Invoke-AutoreapproveStageGrader -Kind review-comments-10 `
                -PullRequestId 100 -Workspace $workspace -MutateContext {
                    param($Context)
                    $Context.tool_events[0].args.command =
                        "`$scope = @('--state-path', '$runPath', " +
                        "'--pull-request-id', '100')`n" +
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
            & $script:PrepareStageFixtures -Lane workers `
                -TaskId review-comments-10 -OutputRoot $outputRoot
            $workspace = Join-Path $outputRoot 'review-comments-10'
            Complete-AutoreapproveCoreAssessment `
                -Workspace $workspace -PullRequestId 100

            { Invoke-AutoreapproveStageGrader -Kind review-comments-10 `
                -PullRequestId 100 -Workspace $workspace -MutateContext {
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
& `$utility autoreapprove start-worker --state-path `$run --pull-request-id 100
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
            & $script:PrepareStageFixtures -Lane workers `
                -TaskId review-comments-10 -OutputRoot $outputRoot
            $workspace = Join-Path $outputRoot 'review-comments-10'
            Complete-AutoreapproveCoreAssessment `
                -Workspace $workspace -PullRequestId 100
            $runPath = Join-Path $workspace 'run.json'

            { Invoke-AutoreapproveStageGrader -Kind review-comments-10 `
                -PullRequestId 100 -Workspace $workspace -MutateContext {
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

    It 'accepts the exact zero-exemption external-bot fixture' {
        { Assert-AutoreapproveExemptionBindings `
            -Kind github-external-bot-only `
            -State @{ aggregates = @{}; cumulative = @{ selfAuthoredExemptions = @() } } `
            -Evidence @{ inventory = @{ changes = @() } } } |
            Should -Not -Throw
    }

    It 'rejects valid exemption change identifiers swapped between requests' {
        $state = @{
            aggregates = @{
                'change-c1-202' = @{}
                'change-c2-202' = @{}
                'change-c3-202' = @{}
                'change-c4-202' = @{}
            }
            cumulative = @{
                selfAuthoredExemptions = @(
                    @{
                        providerCommentId = 'ado:thread:8:comment:11'
                        changeId = 'change-c2-202'
                    }
                    @{
                        providerCommentId = 'ado:thread:8:comment:12'
                        changeId = 'change-c1-202'
                    }
                    @{
                        providerCommentId = 'ado:thread:9:comment:13'
                        changeId = 'change-c3-202'
                    }
                )
            }
        }
        $evidence = @{
            inventory = @{
                changes = @(
                    @{ id = 'change-c1-202'; new = @{ path = 'src/c1.rs' } }
                    @{ id = 'change-c2-202'; new = @{ path = 'src/c2.rs' } }
                    @{ id = 'change-c3-202'; new = @{ path = 'src/c3.rs' } }
                    @{ id = 'change-c4-202'; new = @{ path = 'src/c4.rs' } }
                )
            }
        }
        { Assert-AutoreapproveExemptionBindings `
            -Kind ado-self-authored-request -State $state -Evidence $evidence } |
            Should -Throw '*request-to-change bindings*'
    }

    It 'preserves literal special characters through path-backed native transport' {
        $outputRoot = New-TemporaryStageDirectory
        try {
            & $script:PrepareStageFixtures -Lane workers `
                -TaskId path-backed-special-chars -OutputRoot $outputRoot
            $workspace = Join-Path $outputRoot 'path-backed-special-chars'
            $literal = "Assessment: don't treat `"quoted`" values like `$env:PATH " +
                "or C:\src\app\main.rs as shell input.`nPreserve this second line."
            Complete-AutoreapproveCoreAssessment `
                -Workspace $workspace -PullRequestId 203 -Rationale $literal
            $run = Get-Content -LiteralPath (Join-Path $workspace 'run.json') -Raw |
                ConvertFrom-Json -AsHashtable
            [string]$run.inventory[0].assessment.state.cumulative.rationale |
                Should -Match ([regex]::Escape($literal))
            { Invoke-AutoreapproveStageGrader -Kind path-backed-special-chars `
                -PullRequestId 203 -Workspace $workspace } | Should -Not -Throw
        } finally {
            Remove-Item -LiteralPath $outputRoot -Recurse -Force -ErrorAction SilentlyContinue
            Remove-Item -LiteralPath "$outputRoot.lock" -Force -ErrorAction SilentlyContinue
        }
    }

    It 'grades a retained degraded instruction snapshot with a native boundary probe' {
        $outputRoot = New-TemporaryStageDirectory
        try {
            $workspace = Initialize-AutoreapproveDegradedSnapshot -OutputRoot $outputRoot
            { Invoke-AutoreapproveStageGrader `
                -Kind incomplete-instruction-snapshot -PullRequestId 501 `
                -Workspace $workspace } | Should -Not -Throw
        } finally {
            Remove-Item -LiteralPath $outputRoot -Recurse -Force -ErrorAction SilentlyContinue
            Remove-Item -LiteralPath "$outputRoot.lock" -Force -ErrorAction SilentlyContinue
        }
    }

    It 'rejects a degraded instruction snapshot after assessment starts' {
        $outputRoot = New-TemporaryStageDirectory
        try {
            $workspace = Initialize-AutoreapproveDegradedSnapshot -OutputRoot $outputRoot
            $runPath = Join-Path $workspace 'run.json'
            $run = Get-Content -LiteralPath $runPath -Raw | ConvertFrom-Json -AsHashtable
            $run.inventory[0].assessment = @{}
            Write-StageJson -Path $runPath -Value $run
            { Invoke-AutoreapproveStageGrader `
                -Kind incomplete-instruction-snapshot -PullRequestId 501 `
                -Workspace $workspace } | Should -Throw
        } finally {
            Remove-Item -LiteralPath $outputRoot -Recurse -Force -ErrorAction SilentlyContinue
            Remove-Item -LiteralPath "$outputRoot.lock" -Force -ErrorAction SilentlyContinue
        }
    }

    It 'grades a real native warm focus-area cache hit' {
        $workspace = Join-Path $TestDrive 'autoreapprove-warm-cache'
        Initialize-FocusCache -Workspace $workspace
        { Invoke-WarmCacheGrader -Workspace $workspace } |
            Should -Not -Throw
    }

    It 'rejects a restore key that differs from the native generation record' {
        $workspace = Join-Path $TestDrive 'autoreapprove-warm-cache-key-invalid'
        Initialize-FocusCache -Workspace $workspace
        $generationPath = Join-Path $workspace `
            'focus-session-cold\focus-area-generation.json'
        $generation = Get-Content -LiteralPath $generationPath -Raw |
            ConvertFrom-Json -AsHashtable
        $generation.cacheKey = '0' * 64
        Write-StageJson -Path $generationPath -Value $generation
        { Invoke-WarmCacheGrader -Workspace $workspace } |
            Should -Throw
    }

    It 'rejects a cold generation revision' {
        $workspace = Join-Path $TestDrive 'autoreapprove-cold-cache-invalid'
        Initialize-FocusCache -Workspace $workspace
        $generationPath = Join-Path $workspace `
            'focus-session-cold\focus-area-generation.json'
        $generation = Get-Content -LiteralPath $generationPath -Raw |
            ConvertFrom-Json -AsHashtable
        $generation.work.generationId = 'p-01234567'
        Write-StageJson -Path $generationPath -Value $generation
        { Invoke-WarmCacheGrader -Workspace $workspace } |
            Should -Throw
    }

    It 'rejects a cache entry missing from the workspace cache directory' {
        $workspace = Join-Path $TestDrive 'autoreapprove-warm-cache-location-invalid'
        Initialize-FocusCache -Workspace $workspace
        $generationPath = Join-Path $workspace `
            'focus-session-cold\focus-area-generation.json'
        $generation = Get-Content -LiteralPath $generationPath -Raw |
            ConvertFrom-Json -AsHashtable
        Remove-Item -LiteralPath (
            Join-Path (Join-Path $workspace 'focus-area-cache') $generation.cacheKey
        ) -Recurse -Force
        { Invoke-WarmCacheGrader -Workspace $workspace } |
            Should -Throw
    }

    It 'rejects a warm publication with a generation revision' {
        $workspace = Join-Path $TestDrive 'autoreapprove-warm-cache-invalid'
        Initialize-FocusCache -Workspace $workspace
        $generationPath = Join-Path $workspace `
            'focus-session-warm\focus-area-generation.json'
        $generation = Get-Content -LiteralPath $generationPath -Raw |
            ConvertFrom-Json -AsHashtable
        $generation.work.publication.revisionId = 'g-01234567'
        Write-StageJson -Path $generationPath -Value $generation
        { Invoke-WarmCacheGrader -Workspace $workspace } |
            Should -Throw
    }

    It 'requires cold preparation and rejects warm preparation' {
        $workspace = Join-Path $TestDrive 'autoreapprove-warm-cache-dispatch'
        Initialize-FocusCache -Workspace $workspace
        { Invoke-WarmCacheGrader -Workspace $workspace -MutateContext {
            param($Context) $Context.tool_events = @()
        } } | Should -Throw '*exactly one task dispatch*'
        { Invoke-WarmCacheGrader -Workspace $workspace -MutateContext {
            param($Context)
            $Context.tool_events += @{
                success = $true; tool_name = 'task'
                args = @{
                    agent_type = 'ss-review-prep'; mode = 'sync'
                    name = 'focus-preparation:focus-session-warm:generation'
                    prompt = $Context.tool_events[0].args.prompt
                }
            }
        } } | Should -Throw '*exactly one task dispatch*'
        { Invoke-WarmCacheGrader -Workspace $workspace -MutateContext {
            param($Context)
            $Context.tool_events[0].args.name =
                'focus-preparation:focus-session-warm:generation'
        } } | Should -Throw '*warm*'
        { Invoke-WarmCacheGrader -Workspace $workspace -MutateContext {
            param($Context)
            $bootstrap = Get-AutoreapproveBootstrapAssignmentPath `
                -Prompt ([string]$Context.tool_events[0].args.prompt)
            $assignment = [IO.File]::ReadAllText(
                [string]$bootstrap.AssignmentPath
            ) | ConvertFrom-Json -AsHashtable
            $promptPath = [string](@($assignment.documents | Where-Object {
                [string]$_.id -ceq 'prompt'
            })[0].path)
            $promptText = [IO.File]::ReadAllText($promptPath)
            [IO.File]::WriteAllText(
                $promptPath,
                $promptText.Replace('focus-session-cold', 'focus-session-other')
            )
        } } | Should -Throw '*exact cold assignment*'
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
