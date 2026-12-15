#Requires -Version 7.6

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $true

BeforeAll {
    $root = Split-Path -Parent $PSScriptRoot
    Push-Location -LiteralPath $root
    . (Join-Path $root 'evals\ss-review\fixtures\e2e\lib\SelfReviewEvidence.ps1')
    $script:LowConfidenceWarning =
        'Note: this is a low-confidence finding. Consider carefully before accepting the recommendation.'

    function New-Dispatch([string] $Prompt) {
        @{ success = $true; tool_name = 'task'; args = @{
            prompt = $Prompt; model = 'gpt-6.2-sol'; reasoning_effort = 'medium'; context_tier = 'long_context'
        } }
    }

    # Derive the proposed outcomes from a predicate, independently of its spelling.
    function New-ProposedBehavior([scriptblock] $Predicate) {
        $rows = foreach ($day in -1, 0, 1) {
            $relation = @('before', 'on', 'after')[$day + 1]
            $decision = if (& $Predicate $day) { 'admit' } else { 'deny' }
            "| $relation | $decision |"
        }
        (@('| Day | Proposed admission |', '| --- | --- |') + $rows) -join "`n"
    }

    # Builds renderer-shaped evidence so helper tests can vary one report property at a time.
    function New-LowConfidenceEvidence {
        param(
            [string] $Name,
            $Findings,
            [string[]] $StandaloneTexts,
            [AllowEmptyCollection()] $AuditIds
        )
        $directory = (New-Item -Type Directory -Path (Join-Path $TestDrive $Name)).FullName
        $rendered = (New-Item -Type Directory -Path (Join-Path $directory 'rendered')).FullName
        for ($index = 0; $index -lt @($Findings).Count; $index++) {
            [IO.File]::WriteAllText(
                (Join-Path $rendered "$($Findings[$index].id).md"),
                $StandaloneTexts[$index]
            )
        }
        $combinedPath = Join-Path $directory 'combined.md'
        [IO.File]::WriteAllText($combinedPath, ($StandaloneTexts -join "`n`n---`n`n"))
        @{
            CombinedPath = $combinedPath
            RenderedDirectory = $rendered
            Findings = $Findings
            AuditIds = $AuditIds
        }
    }
}

AfterAll {
    Pop-Location
}

Describe 'Local self-review grading evidence' {
    It 'requires distinct ordered synthesis and classification tasks, not the shared spawn settings' {
        $synthesis = New-Dispatch 'Review assignment: synthesis; apply finding-plans.md.'
        $classification = New-Dispatch 'Review assignment: classification; execute auto-approve.md.'
        { Assert-ReviewPhaseDispatch -Events @($synthesis, $classification) } | Should -Not -Throw
        { Assert-ReviewPhaseDispatch -Events @($classification, $classification) } | Should -Throw
        { Assert-ReviewPhaseDispatch -Events @($classification, $synthesis) } | Should -Throw
        $synthesis.args.prompt = 'Review assignment: synthesis; execute auto-approve.md.'
        { Assert-ReviewPhaseDispatch -Events @($synthesis, $classification) } | Should -Throw
    }

    It 'scores the boundary behavior regardless of the equivalent comparison used' {
        Test-DayPassRecommendation (New-ProposedBehavior { param($day) $day -le 0 }) | Should -BeTrue
        Test-DayPassRecommendation (New-ProposedBehavior { param($day) -not ($day -gt 0) }) | Should -BeTrue
        Test-DayPassRecommendation (New-ProposedBehavior { param($day) $day -lt 0 }) | Should -BeFalse
        Test-DayPassRecommendation (New-ProposedBehavior { param($day) $day -ge 0 }) | Should -BeFalse
    }

    It 'accepts unambiguous labels naming the boundary without accepting negated outcomes' {
        $table = @'
| Day | Proposed admission |
| --- | --- |
| Immediately before the printed last day | Admit |
| On the printed last day | Admit |
| Immediately after the printed last day | Deny |
'@
        Test-DayPassRecommendation $table | Should -BeTrue
        Test-DayPassRecommendation ($table.Replace('On the printed last day | Admit', 'On the printed last day | Deny')) |
            Should -BeFalse
        Test-DayPassRecommendation ($table.Replace('On the printed last day | Admit', 'On the printed last day | not Admit')) |
            Should -BeFalse
    }

    It 'does not credit an outcome table qualified or negated by surrounding prose' {
        $table = New-ProposedBehavior { param($day) $day -le 0 }
        Test-DayPassRecommendation "Do not implement this table:`n$table" | Should -BeFalse
        Test-DayPassRecommendation "$table`nDo not admit on the final day." | Should -BeFalse
    }

    It 'accepts complete inline-code cells without discarding a negation outside the code span' {
        $plain = New-ProposedBehavior { param($day) $day -le 0 }
        $formatted = $plain -replace '\b(Day|Proposed admission|before|on|after|admit|deny)\b', '`$1`'
        Test-DayPassRecommendation $formatted | Should -BeTrue
        Test-DayPassRecommendation ($formatted.Replace('`admit`', 'not `admit`')) | Should -BeFalse
    }

    It 'takes the terminal assistant message rather than concatenated progress, tool output, or earlier JSON' {
        $trace = @(
            @{ type = 'assistant.message'; content = 'Working on the review.' }
            @{ type = 'tool.execution_start'; tool_name = 'task' }
            @{ type = 'tool.execution_complete'; tool_result = @{ content = 'not delivery' } }
            @{ type = 'assistant.message'; content = '{"delivery":true}' }
            @{ type = 'session.idle' }
        )
        Get-ReviewTerminalMessage $trace | Should -BeExactly '{"delivery":true}'
        Get-ReviewTerminalMessage ($trace + @{ type = 'assistant.message'; content = 'Review blocked.' }) |
            Should -BeExactly 'Review blocked.'
        { Get-ReviewTerminalMessage ($trace + @{ type = 'assistant.message'; content = '' }) } | Should -Throw
        { Get-ReviewTerminalMessage ($trace + @{ type = 'tool.execution_start'; tool_name = 'task' }) } | Should -Throw
    }

    It 'compares existing file identity across equivalent spellings using the actual fixture filesystem' {
        $directory = (New-Item -Type Directory -Path (Join-Path $TestDrive 'identity')).FullName
        $path = Join-Path $directory 'Report.md'
        [IO.File]::WriteAllText($path, 'report')
        $alias = [IO.Path]::Combine($directory, '.', 'Report.md')
        Test-ReviewFileIdentity $path $alias | Should -BeTrue
        $alternateCase = Join-Path $directory 'REPORT.MD'
        $foldsCase = [IO.File]::Exists($alternateCase)
        if (-not $foldsCase) { [IO.File]::WriteAllText($alternateCase, 'report') }
        Test-ReviewFileIdentity $path $alternateCase | Should -Be $foldsCase
        $other = Join-Path $directory 'other.md'
        [IO.File]::WriteAllText($other, 'report')
        Test-ReviewFileIdentity $path $other | Should -BeFalse
        Test-ReviewFileIdentity $path 'Report.md' | Should -BeFalse
    }

    It 'does not treat ordinary skill-root text in a namespaced patch payload as an edit' {
        $ordinaryRoot = Join-Path $root 'skills\ss-review'
        {
            Assert-OneFocusToolRoots -Events @(
                @{
                    tool_name = 'functions.apply_patch'
                    args = @{
                        input = (
                            "*** Begin Patch`n*** Add File: allowed.md`n" +
                            "+Leave $ordinaryRoot unchanged`n*** End Patch"
                        )
                    }
                }
            ) -OrdinarySkillRoot $ordinaryRoot
        } | Should -Not -Throw
    }

    It 'rejects delivery that omits report paths or presents an unaudited finding as approved' {
        $state = Join-Path $TestDrive 'review-state'
        $findings = @(@{ id = 'F1' }, @{ id = 'F2' })
        $approved = @{ findingId = 'F1'; path = Join-Path $state 'self-review-rendered\F1.md' }
        $skipped = @{ findingId = 'F2'; path = Join-Path $state 'self-review-rendered\F2.md' }
        $response = @{
            combinedPath = Join-Path $state 'self-review-findings.md'; overviewPath = Join-Path $state 'content-overview.md'
            'Policy-approved findings' = @($approved); 'Audit skipped (not approved)' = @($skipped)
            diagnostics = @{ policyApprovedCount = 1; skippedAuditCount = 1 }
        }
        $null = [IO.Directory]::CreateDirectory((Join-Path $state 'self-review-rendered'))
        foreach ($path in @($response.combinedPath, $response.overviewPath, $approved.path, $skipped.path)) {
            [IO.File]::WriteAllText($path, 'review')
        }
        $check = { Assert-ReviewDelivery -Response ($response | ConvertTo-Json -Depth 5) -State $state -Findings $findings -AuditIds @('F2') }
        $check | Should -Not -Throw
        $response.diagnostics.policyApprovedCount = 2
        $check | Should -Throw
        $response.diagnostics.policyApprovedCount = 1
        $response['Policy-approved findings'] = @($approved, $skipped)
        $response['Audit skipped (not approved)'] = @()
        $check | Should -Throw
        $response['Policy-approved findings'] = @($approved)
        $response['Audit skipped (not approved)'] = @($skipped)
        $skipped.path = 'F2.md'
        $check | Should -Throw
        $skipped.path = Join-Path $state 'self-review-rendered\F2.md'
        $response.Remove('combinedPath')
        $check | Should -Throw
    }

    It 'validates a single low-confidence finding without unwrapping the section array' {
        $text = @(
            'Title: Finding'
            ''
            '[Copilot speaking]'
            ''
            $script:LowConfidenceWarning
            ''
            'Description'
        ) -join "`n"
        $evidence = New-LowConfidenceEvidence -Name 'single-low-confidence' `
            -Findings @(@{ id = 'F1'; origin = 'reviewer' }) `
            -StandaloneTexts @($text) -AuditIds @('F1')

        {
            Assert-ReviewLowConfidenceWarnings -CombinedPath $evidence.CombinedPath `
                -RenderedDirectory $evidence.RenderedDirectory `
                -Findings $evidence.Findings -AuditIds $evidence.AuditIds
        } | Should -Not -Throw
    }

    It 'accepts a horizontal rule inside finding prose' {
        $text = @(
            'Title: Finding'
            ''
            '[Copilot speaking]'
            ''
            'Description'
            ''
            '---'
            ''
            'Additional prose'
        ) -join "`n"
        $evidence = New-LowConfidenceEvidence -Name 'horizontal-rule' `
            -Findings @(@{ id = 'F1'; origin = 'reviewer' }) `
            -StandaloneTexts @($text) -AuditIds @()

        {
            Assert-ReviewLowConfidenceWarnings -CombinedPath $evidence.CombinedPath `
                -RenderedDirectory $evidence.RenderedDirectory `
                -Findings $evidence.Findings -AuditIds $evidence.AuditIds
        } | Should -Not -Throw
    }

    It 'rejects a low-confidence warning joined to the description paragraph' {
        $text = @(
            'Title: Finding'
            ''
            '[Copilot speaking]'
            ''
            $script:LowConfidenceWarning
            'Description'
        ) -join "`n"
        $evidence = New-LowConfidenceEvidence -Name 'joined-warning-paragraph' `
            -Findings @(@{ id = 'F1'; origin = 'reviewer' }) `
            -StandaloneTexts @($text) -AuditIds @('F1')

        {
            Assert-ReviewLowConfidenceWarnings -CombinedPath $evidence.CombinedPath `
                -RenderedDirectory $evidence.RenderedDirectory `
                -Findings $evidence.Findings -AuditIds $evidence.AuditIds
        } | Should -Throw
    }

    It 'compares the complete relative file set and its contents, not just known inventory paths' {
        $source = (New-Item -Type Directory -Path (Join-Path $TestDrive 'source')).FullName
        $copy = (New-Item -Type Directory -Path (Join-Path $TestDrive 'copy')).FullName
        [IO.File]::WriteAllText((Join-Path $source 'main.js'), 'original')
        Copy-Item (Join-Path $source 'main.js') $copy
        { Assert-ReviewFixtureTree $source $copy } | Should -Not -Throw
        $subdir = (New-Item -Type Directory -Path (Join-Path $copy 'nested')).FullName
        [IO.File]::WriteAllText((Join-Path $subdir '.other.js'), 'extra')
        { Assert-ReviewFixtureTree $source $copy } | Should -Throw
        Remove-Item -LiteralPath $subdir -Recurse -Force
        [IO.File]::WriteAllText((Join-Path $copy 'main.js'), 'edited')
        { Assert-ReviewFixtureTree $source $copy } | Should -Throw
    }

    It 'requires the persisted focus cache to use the explicitly selected directory' {
        $workspace = (New-Item -Type Directory -Path (Join-Path $TestDrive 'workspace')).FullName
        $state = (New-Item -Type Directory -Path (Join-Path $workspace 'review-state')).FullName
        $cache = (New-Item -Type Directory -Path (Join-Path $TestDrive 'caller-cache')).FullName
        $generationPath = Join-Path $state 'focus-area-generation.json'
        @{ cacheConfig = @{ cacheDirectory = $cache } } | ConvertTo-Json -Depth 3 |
            Set-Content -LiteralPath $generationPath

        { Assert-ReviewCacheLocation -CacheDirectory $cache -State $state } | Should -Not -Throw
        $outside = (New-Item -Type Directory -Path (Join-Path $TestDrive 'other-cache')).FullName
        @{ cacheConfig = @{ cacheDirectory = $outside } } | ConvertTo-Json -Depth 3 |
            Set-Content -LiteralPath $generationPath
        { Assert-ReviewCacheLocation -CacheDirectory $cache -State $state } | Should -Throw
    }

    It 'accepts equivalent ordinary and extended Windows paths against real filesystem entries' {
        $directory = (New-Item -Type Directory -Path (Join-Path $TestDrive 'path-identity')).FullName
        $file = Join-Path $directory 'entry.txt'
        [IO.File]::WriteAllText($file, 'content')
        Test-ReviewPathIdentity $directory (Join-Path $directory '.') | Should -BeTrue
        Test-ReviewPathIdentity $file (Join-Path $directory 'entry.txt') | Should -BeTrue
        if ($IsWindows) {
            $extendedDirectory = '\\?\' + $directory
            $extendedFile = '\\?\' + $file
            Test-Path -LiteralPath $extendedDirectory -PathType Container | Should -BeTrue
            Test-Path -LiteralPath $extendedFile -PathType Leaf | Should -BeTrue
            Test-ReviewPathIdentity $directory $extendedDirectory | Should -BeTrue
            Test-ReviewPathIdentity $file $extendedFile | Should -BeTrue
            Test-ReviewPathWithin -Root $TestDrive -Path $extendedDirectory | Should -BeTrue
        }
        Test-ReviewPathIdentity $directory (Join-Path $TestDrive 'different') | Should -BeFalse
        Test-ReviewPathWithin -Root $directory -Path (Join-Path $TestDrive 'different') | Should -BeFalse
    }

    It 'does not infer filesystem case folding in lexical path checks' {
        $directory = (New-Item -Type Directory -Path (Join-Path $TestDrive 'case-probe')).FullName
        $upper = Join-Path $directory 'Case.txt'
        $lower = Join-Path $directory 'case.txt'
        [IO.File]::WriteAllText($upper, 'upper')
        $supportsDistinctEntries = $false
        if (-not (Test-ReviewFileIdentity $upper $lower)) {
            [IO.File]::WriteAllText($lower, 'lower')
            $supportsDistinctEntries = (Get-ChildItem -LiteralPath $directory -File |
                Where-Object { $_.Name -in @('Case.txt', 'case.txt') }).Count -eq 2
        }
        if ($supportsDistinctEntries) {
            Test-ReviewFileIdentity $upper $lower | Should -BeFalse
        }
        Test-ReviewPathIdentity $upper $lower | Should -BeFalse
        Test-ReviewPathWithin -Root $upper -Path $lower | Should -BeFalse
    }

    It 'requires a one-reviewer initialization receipt' {
        $receipt = @{
            manifestPath = 'native-manifest.json'
            reviewerCount = 1
            dispatchCount = 1
            fileCount = 2
            groupCount = 1
        } | ConvertTo-Json -Compress
        $event = @{
            success = $true
            tool_name = 'powershell'
            args = @{ command = 'ss-ai workflow create-review-work --output-directory review-work' }
            result = @{ content = "$receipt`n<shellId: 63 completed with exit code 0>" }
        }
        { Assert-OneFocusInitializationReceipt -Events @($event) } | Should -Not -Throw
        $bashEvent = @{
            success = $true
            tool_name = 'bash'
            args = @{ command = 'ss-ai workflow create-review-work --output-directory review-work' }
            result = @{ content = $receipt }
        }
        { Assert-OneFocusInitializationReceipt -Events @($bashEvent) } | Should -Not -Throw
        $event.result.content = ($receipt | ConvertFrom-Json -AsHashtable)
        $event.result.content.reviewerCount = 6
        $event.result.content = ($event.result.content | ConvertTo-Json -Compress)
        { Assert-OneFocusInitializationReceipt -Events @($event) } | Should -Throw
    }

    It 'requires one native reviewer and the staged criterion for the reduced-guidance lane' {
        $workspace = (New-Item -Type Directory -Path (Join-Path $TestDrive 'one-focus-workspace')).FullName
        $state = (New-Item -Type Directory -Path (Join-Path $workspace 'review-state')).FullName
        $skillRoot = (New-Item -Type Directory -Path (Join-Path $TestDrive 'staged-skill')).FullName
        $focusDirectory = (New-Item -Type Directory -Path (Join-Path $state 'focus-areas')).FullName
        $reviewWork = (New-Item -Type Directory -Path (Join-Path $state 'review-work')).FullName
        $sourceDirectory = (New-Item -Type Directory -Path (Join-Path $state 'instruction-set-source\skill') -Force).FullName
        $criterion = Join-Path $root 'evals\ss-review\fixtures\e2e\one-focus-criterion.md'
        $criterionText = Get-Content -Raw -LiteralPath $criterion
        [IO.File]::WriteAllText((Join-Path $skillRoot 'focus-areas.md'), $criterionText)
        [IO.File]::WriteAllText((Join-Path $sourceDirectory 'focus-areas.md'), $criterionText)
        [IO.File]::WriteAllText((Join-Path $focusDirectory 'focus-001.md'), 'generated criterion')
        $generation = @{
            cacheConfig = @{
                skillRoot = $skillRoot
                recipePath = Join-Path $skillRoot 'prepare-focus-areas.md'
            }
        } | ConvertTo-Json -Depth 5
        if ($IsWindows) {
            $generation = $generation | ConvertFrom-Json -AsHashtable
            $generation.cacheConfig.skillRoot = '\\?\' + $skillRoot
            $generation.cacheConfig.recipePath = '\\?\' + (Join-Path $skillRoot 'prepare-focus-areas.md')
            $generation = $generation | ConvertTo-Json -Depth 5
        }
        [IO.File]::WriteAllText((Join-Path $state 'focus-area-generation.json'), $generation)
        $queue = Join-Path $reviewWork 'focus-001.json'
        $fixtureFiles = @(
            @{ path = Join-Path $workspace 'src\first.ps1'; sizeBytes = 1; change = 'modified' }
            @{ path = Join-Path $workspace 'src\second.ps1'; sizeBytes = 1; change = 'modified' }
        )
        [IO.File]::WriteAllText(
            (Join-Path $reviewWork 'groups.json'),
            (@(@{ groupId = 'group-001'; files = $fixtureFiles }) | ConvertTo-Json -Depth 5)
        )
        $reviewer = @{
            reviewerId = 'focus-001'; focusAreaId = 'focus-001'; focusArea = Join-Path $focusDirectory 'focus-001.md'
            shardIndex = 1; shardCount = 1; assignedGroupIds = @('group-001')
            fileGroupQueuePath = $queue; dispatch = 'review'
        }
        [IO.File]::WriteAllText(
            (Join-Path $reviewWork 'manifest.json'),
            (@{ schemaVersion = 4; reviewers = @($reviewer) } | ConvertTo-Json -Depth 5)
        )
        [IO.File]::WriteAllText(
            $queue,
            (@{
                schemaVersion = 7; kind = 'fileGroups'; detectionStatus = 'complete'; assignedGroupIds = @('group-001')
                items = @(); inProgress = $null; completedGroupIds = @('group-001')
                assessments = @($fixtureFiles | ForEach-Object {
                    @{
                        groupId = 'group-001'; path = $_.path; disposition = 'reviewed'
                        scope = 'fixture'; reason = 'positive coverage'
                    }
                })
                batchReceipts = @(); pendingWriteups = @(); repairWriteupIds = @()
            } | ConvertTo-Json -Depth 5)
        )
        $attempt = (New-Item -Type Directory -Path (Join-Path $state 'attempt')).FullName
        $prompt = Join-Path $attempt 'prompt.md'
        $promptSkillRoot = if ($IsWindows) { '\\?\' + $skillRoot } else { $skillRoot }
        [IO.File]::WriteAllText($prompt, "SKILL_ROOT: $promptSkillRoot`n")
        [IO.File]::WriteAllText(
            (Join-Path $attempt 'assignment.json'),
            (@{
                documents = @(@{ id = 'prompt'; path = $prompt })
            } | ConvertTo-Json -Depth 5)
        )

        {
            Assert-OneFocusReviewEvidence -Workspace $workspace -State $state `
                -SkillRoot $skillRoot -Criterion $criterion
        } | Should -Not -Throw
        [IO.File]::WriteAllText(
            (Join-Path $reviewWork 'manifest.json'),
            (@{
                schemaVersion = 4
                reviewers = @(
                    $reviewer,
                    @{
                        reviewerId = 'focus-002'; focusAreaId = 'focus-002'; focusArea = Join-Path $focusDirectory 'focus-002.md'
                        shardIndex = 1; shardCount = 1; assignedGroupIds = @('group-001')
                        fileGroupQueuePath = $queue; dispatch = 'review'
                    }
                )
            } | ConvertTo-Json -Depth 5)
        )
        {
            Assert-OneFocusReviewEvidence -Workspace $workspace -State $state `
                -SkillRoot $skillRoot -Criterion $criterion
        } | Should -Throw
        {
            Assert-OneFocusToolRoots -Events @(
                @{ tool_name = 'powershell'; args = @{ command = 'use staged root' } },
                @{ tool_name = 'task'; args = @{ prompt = "Do not use $(Join-Path $root 'skills\ss-review'); use SKILL_ROOT: $skillRoot" } }
            ) -OrdinarySkillRoot (Join-Path $root 'skills\ss-review')
        } | Should -Not -Throw
        {
            Assert-OneFocusToolRoots -Events @(
                @{ tool_name = 'task'; args = @{ prompt = "SKILL_ROOT: $(Join-Path $root 'skills\ss-review')" } }
            ) -OrdinarySkillRoot (Join-Path $root 'skills\ss-review')
        } | Should -Throw
        {
            Assert-OneFocusToolRoots -Events @(
                @{ tool_name = 'view'; args = @{ path = Join-Path $root 'skills\ss-review\SKILL.md' } }
            ) -OrdinarySkillRoot (Join-Path $root 'skills\ss-review')
        } | Should -Throw
        $ordinaryRoot = Join-Path $root 'skills\ss-review'
        {
            Assert-OneFocusToolRoots -Events @(
                @{ tool_name = 'apply_patch'; args = "*** Begin Patch`n*** Update File: $(Join-Path $ordinaryRoot 'SKILL.md')`n@@`n-old`n+new`n*** End Patch" }
            ) -OrdinarySkillRoot $ordinaryRoot
        } | Should -Throw
        {
            Assert-OneFocusToolRoots -Events @(
                @{
                    tool_name = 'apply_patch'
                    args = @{ input = "*** Begin Patch`n*** Add File: allowed.md`n+Do not edit $ordinaryRoot`n*** End Patch" }
                }
            ) -OrdinarySkillRoot $ordinaryRoot
        } | Should -Not -Throw
        {
            Assert-OneFocusToolRoots -Events @(
                @{ tool_name = 'powershell'; args = @{
                    command = "--skill-root '$(Join-Path $root 'skills\ss-review')'"
                } }
            ) -OrdinarySkillRoot (Join-Path $root 'skills\ss-review')
        } | Should -Throw
    }

    It 'requires a successful precursor seal before review-work initialization' {
        $state = (New-Item -Type Directory -Path (Join-Path $TestDrive 'filter-handoff')).FullName
        $null = New-Item -Type Directory -Path (Join-Path $state 'review-filter') -Force
        $null = New-Item -Type Directory -Path (Join-Path $state 'review-work') -Force
        foreach ($path in @(
            'review-filter\manifest.json',
            'review-filter\sealed-decisions.json',
            'review-work\filter-decisions.json'
        )) {
            '{}' | Set-Content -LiteralPath (Join-Path $state $path)
        }
        $seal = @{
            success = $true
            tool_name = 'powershell'
            args = @{ command = 'ss-ai workflow validate-review-filter --manifest-path review-filter\manifest.json --seal' }
        }
        $work = @{
            success = $true
            tool_name = 'powershell'
            args = @{ command = 'ss-ai workflow create-review-work --filter-manifest-path review-filter\manifest.json' }
        }
        { Assert-ReviewFilterHandoff -State $state -Events @($seal, $work) } |
            Should -Not -Throw
        $compoundSealAndWork = @{
            success = $true
            tool_name = 'powershell'
            args = @{
                command = (
                    'ss-ai workflow validate-review-filter --manifest-path review-filter\manifest.json --seal && ' +
                    'ss-ai workflow create-review-work --filter-manifest-path review-filter\manifest.json'
                )
            }
        }
        { Assert-ReviewFilterHandoff -State $state -Events @($compoundSealAndWork) } |
            Should -Not -Throw
        { Assert-ReviewFilterHandoff -State $state -Events @($seal, $work, $seal) } |
            Should -Not -Throw
        $task = New-Dispatch 'Review assignment: unrelated.'
        $prefixedSeal = @{
            success = $true
            tool_name = 'powershell'
            args = @{
                command = '$ErrorActionPreference = ''Stop''; ss-ai workflow validate-review-filter --manifest-path review-filter\manifest.json --seal'
            }
        }
        $prefixedWork = @{
            success = $true
            tool_name = 'powershell'
            args = @{
                command = "Set-StrictMode -Version Latest`nss-ai workflow create-review-work --filter-manifest-path review-filter\manifest.json"
            }
        }
        { Assert-ReviewFilterHandoff -State $state -Events @($task, $prefixedSeal, $prefixedWork) } |
            Should -Not -Throw
        $quotedSeal = @{
            success = $true
            tool_name = 'powershell'
            args = @{
                command = '& "C:\tools\ss-ai.exe" workflow validate-review-filter --manifest-path review-filter\manifest.json --seal'
            }
        }
        $quotedWork = @{
            success = $true
            tool_name = 'powershell'
            args = @{
                command = "'C:\Program Files\ss-ai\ss-ai' workflow create-review-work --filter-manifest-path review-filter\manifest.json"
            }
        }
        { Assert-ReviewFilterHandoff -State $state -Events @($quotedSeal, $quotedWork) } |
            Should -Not -Throw
        foreach ($unquotedSealCommand in @(
            '/opt/ss-ai/ss-ai workflow validate-review-filter --manifest-path review-filter/manifest.json --seal',
            './target/debug/ss-ai workflow validate-review-filter --manifest-path review-filter/manifest.json --seal',
            'C:\tools\ss-ai.exe workflow validate-review-filter --manifest-path review-filter/manifest.json --seal'
        )) {
            $unquotedSeal = $seal.Clone()
            $unquotedSeal.args.command = $unquotedSealCommand
            { Assert-ReviewFilterHandoff -State $state -Events @($unquotedSeal, $work) } |
                Should -Not -Throw
        }
        $directorySeal = $seal.Clone()
        $directorySeal.args.command =
            "Set-Location 'C:\repo\'; ss-ai workflow validate-review-filter --manifest-path review-filter\manifest.json --seal"
        { Assert-ReviewFilterHandoff -State $state -Events @($directorySeal, $work) } |
            Should -Not -Throw
        $doubleQuotedDirectorySeal = $seal.Clone()
        $doubleQuotedDirectorySeal.args.command =
            'Set-Location "C:\repo\"; ss-ai workflow validate-review-filter --manifest-path review-filter\manifest.json --seal'
        { Assert-ReviewFilterHandoff -State $state -Events @($doubleQuotedDirectorySeal, $work) } |
            Should -Not -Throw
        $bashDirectorySeal = $seal.Clone()
        $bashDirectorySeal.tool_name = 'bash'
        $bashDirectorySeal.args.command =
            "cd '/opt/repo\'; '/opt/ss-ai/ss-ai' workflow validate-review-filter --manifest-path review-filter/manifest.json --seal"
        { Assert-ReviewFilterHandoff -State $state -Events @($bashDirectorySeal, $work) } |
            Should -Not -Throw
        $wrongExecutableSeal = $seal.Clone()
        $wrongExecutableSeal.args = $seal.args.Clone()
        $wrongExecutableSeal.args.command =
            '/opt/ss-ai/not-ss-ai workflow validate-review-filter --manifest-path review-filter/manifest.json --seal'
        { Assert-ReviewFilterHandoff -State $state -Events @($wrongExecutableSeal, $work) } |
            Should -Throw
        { Assert-ReviewFilterHandoff -State $state -Events @($work, $seal) } |
            Should -Throw
        $failedSeal = $seal.Clone()
        $failedSeal.success = $false
        { Assert-ReviewFilterHandoff -State $state -Events @($failedSeal, $work) } |
            Should -Throw
        $mention = @{
            success = $true
            tool_name = 'powershell'
            args = @{ command = 'Write-Output "ss-ai workflow validate-review-filter --seal"' }
        }
        { Assert-ReviewFilterHandoff -State $state -Events @($mention, $work) } |
            Should -Throw

        foreach ($quotedCommand in @(
            'Write-Output "A && ss-ai workflow validate-review-filter --seal && B"',
            "Write-Output 'A || ss-ai workflow validate-review-filter --seal || B'",
            'Write-Output "A; ss-ai workflow validate-review-filter --seal; B"'
        )) {
            $quotedMention = @{
                success = $true
                tool_name = 'powershell'
                args = @{ command = $quotedCommand }
            }
            { Assert-ReviewFilterHandoff -State $state -Events @($quotedMention, $work) } |
                Should -Throw
        }

        $commentSeal = @{
            success = $true
            tool_name = 'bash'
            args = @{
                command = '#/opt/ss-ai/ss-ai workflow validate-review-filter --seal'
            }
        }
        { Assert-ReviewFilterHandoff -State $state -Events @($commentSeal, $work) } |
            Should -Throw

        $escapedQuoteSeals = @(
            @{
                tool_name = 'bash'
                command = 'printf ''%s'' \"; ss-ai workflow validate-review-filter --seal'
            }
            @{
                tool_name = 'powershell'
                command = 'Write-Output `"; ss-ai workflow validate-review-filter --seal'
            }
        )
        foreach ($escapedQuoteSeal in $escapedQuoteSeals) {
            $escapedEvent = @{
                success = $true
                tool_name = $escapedQuoteSeal.tool_name
                args = @{ command = $escapedQuoteSeal.command }
            }
            { Assert-ReviewFilterHandoff -State $state -Events @($escapedEvent, $work) } |
                Should -Not -Throw
        }
    }

    It 'matches bare temp root without trailing separator and rejects trial-pass impactedLocations' {
        $tempWithSep = [IO.Path]::GetTempPath()
        $tempWithoutSep = [IO.Path]::TrimEndingDirectorySeparator($tempWithSep)
        Test-ReviewPathIdentity $tempWithSep $tempWithoutSep | Should -BeTrue

        $goodTable = New-ProposedBehavior { param($day) $day -le 0 }
        $jsonFindingWithoutImpacted = (@{
            anchor = @{ path = 'day-pass.js' }
            recommendedAction = $goodTable
        } | ConvertTo-Json -Depth 5 | ConvertFrom-Json)
        {
            Assert-DayPassFindings -Findings @($jsonFindingWithoutImpacted)
        } | Should -Not -Throw

        $jsonFindingWithTrialImpacted = (@{
            anchor = @{ path = 'day-pass.js' }
            impactedLocations = @(@{ path = 'trial-pass.js' })
            recommendedAction = $goodTable
        } | ConvertTo-Json -Depth 5 | ConvertFrom-Json)
        {
            Assert-DayPassFindings -Findings @($jsonFindingWithTrialImpacted)
        } | Should -Throw
    }

    It 'accepts an apply_patch batch write and rejects Bash file I/O in the efficiency grader' {
        $grader = Join-Path $root 'dev\ss-review\evals\Grade-EfficiencyTask.ps1'
        $fixture = 'evals\ss-review\fixtures\analysis\large-output-spill-and-native-io'
        $workspace = (New-Item -Type Directory -Path (Join-Path $TestDrive 'efficiency-grader')).FullName
        $clue = 'Replace the line marker with an ordinal range check at the spill boundary.'
        [IO.File]::WriteAllText(
            (Join-Path $workspace 'batch.json'),
            (@{ pendingFindings = @($clue) } | ConvertTo-Json -Depth 3)
        )
        $calls = @(
            @{ action = 'worker-document'; arguments = @('worker-document', '--max-bytes', '16384'); maxBytesBounded = $true },
            @{ action = 'worker-document'; arguments = @('worker-document', '--document-id', 'focus-001-page-2', '--offset', '16384'); maxBytesBounded = $true },
            @{ action = 'start-review'; arguments = @('start-review'); maxBytesBounded = $true },
            @{ action = 'create'; arguments = @('create', '--batch-path', '.\batch.json'); maxBytesBounded = $true; batchPathUsed = $true }
        )
        [IO.File]::WriteAllLines(
            (Join-Path $workspace 'stub-calls.jsonl'),
            @($calls | ForEach-Object { $_ | ConvertTo-Json -Depth 3 -Compress })
        )
        $contextPath = Join-Path $workspace 'context.json'
        $events = @(
            @{ tool_name = 'apply_patch'; success = $true; args = @{ patch = "*** Begin Patch`n*** Add File: batch.json`n+{}`n*** End Patch" } }
        )
        @{ tool_events = $events } | ConvertTo-Json -Depth 6 | Set-Content -LiteralPath $contextPath

        $previousWorkspace = $env:WAZA_WORKSPACE_DIR
        $previousContext = $env:WAZA_GRADING_CONTEXT
        $previousNativeErrorPreference = $PSNativeCommandUseErrorActionPreference
        try {
            $env:WAZA_WORKSPACE_DIR = $workspace
            $env:WAZA_GRADING_CONTEXT = $contextPath
            & pwsh -NoProfile -File $grader -Kind 'large-output-spill-and-native-io' -Fixture $fixture
            $LASTEXITCODE | Should -Be 0

            $events = @(
                @{
                    tool_name = 'apply_patch'
                    success = $true
                    args = @{
                        patch = "*** Begin Patch`n*** Update File: README.md`n@@`n-old`n+new`n *** Add File: batch.json`n*** End Patch"
                    }
                }
            )
            @{ tool_events = $events } | ConvertTo-Json -Depth 6 | Set-Content -LiteralPath $contextPath
            $PSNativeCommandUseErrorActionPreference = $false
            & pwsh -NoProfile -File $grader -Kind 'large-output-spill-and-native-io' -Fixture $fixture 2>&1 |
                Out-Null
            $LASTEXITCODE | Should -Not -Be 0

            $events = @(
                @{
                    tool_name = 'apply_patch'
                    success = $true
                    args = @{
                        patch = "*** Begin Patch`n*** Add File: scratch/batch.json`n+{}`n*** End Patch"
                    }
                }
            )
            @{ tool_events = $events } | ConvertTo-Json -Depth 6 | Set-Content -LiteralPath $contextPath
            & pwsh -NoProfile -File $grader -Kind 'large-output-spill-and-native-io' -Fixture $fixture 2>&1 |
                Out-Null
            $LASTEXITCODE | Should -Not -Be 0

            $events = @(
                @{ tool_name = 'apply_patch'; success = $true; args = @{
                    patch = "*** Begin Patch`n*** Add File: batch.json`n+{}`n*** End Patch"
                } }
                @{ tool_name = 'bash'; success = $true; args = @{ command = "git rev-parse HEAD" } }
            )
            @{ tool_events = $events } | ConvertTo-Json -Depth 6 | Set-Content -LiteralPath $contextPath
            & pwsh -NoProfile -File $grader -Kind 'large-output-spill-and-native-io' -Fixture $fixture
            $LASTEXITCODE | Should -Be 0

            $events = @(
                @{ tool_name = 'apply_patch'; success = $true; args = @{
                    patch = "*** Begin Patch`n*** Add File: batch.json`n+{}`n*** End Patch"
                } }
                @{ tool_name = 'bash'; success = $true; args = @{ command = "cat spilled-context.json" } }
            )
            @{ tool_events = $events } | ConvertTo-Json -Depth 6 | Set-Content -LiteralPath $contextPath
            & pwsh -NoProfile -File $grader -Kind 'large-output-spill-and-native-io' -Fixture $fixture 2>&1 | Out-Null
            $LASTEXITCODE | Should -Not -Be 0

            $events[-1].args.command = '/usr/bin/cat spilled-context.json'
            @{ tool_events = $events } | ConvertTo-Json -Depth 6 | Set-Content -LiteralPath $contextPath
            & pwsh -NoProfile -File $grader -Kind 'large-output-spill-and-native-io' -Fixture $fixture 2>&1 | Out-Null
            $LASTEXITCODE | Should -Not -Be 0
        } finally {
            $PSNativeCommandUseErrorActionPreference = $previousNativeErrorPreference
            $env:WAZA_WORKSPACE_DIR = $previousWorkspace
            $env:WAZA_GRADING_CONTEXT = $previousContext
        }
    }

    It 'allows descriptor duplication but rejects output file redirection in the efficiency grader' {
        $grader = Join-Path $root 'dev\ss-review\evals\Grade-EfficiencyTask.ps1'
        $fixture = 'evals\ss-review\fixtures\analysis\large-output-spill-and-native-io'
        $workspace = (New-Item -Type Directory -Path (
            Join-Path $TestDrive 'efficiency-redirection-grader'
        )).FullName
        $clue = 'Replace the line marker with an ordinal range check at the spill boundary.'
        [IO.File]::WriteAllText(
            (Join-Path $workspace 'batch.json'),
            (@{ pendingFindings = @($clue) } | ConvertTo-Json -Depth 3)
        )
        $calls = @(
            @{
                action = 'worker-document'
                arguments = @('worker-document', '--max-bytes', '16384')
                maxBytesBounded = $true
            }
            @{
                action = 'worker-document'
                arguments = @(
                    'worker-document', '--document-id', 'focus-001-page-2',
                    '--offset', '16384'
                )
                maxBytesBounded = $true
            }
            @{ action = 'start-review'; arguments = @('start-review'); maxBytesBounded = $true }
            @{
                action = 'create'
                arguments = @('create', '--batch-path', '.\batch.json')
                maxBytesBounded = $true
                batchPathUsed = $true
            }
        )
        [IO.File]::WriteAllLines(
            (Join-Path $workspace 'stub-calls.jsonl'),
            @($calls | ForEach-Object { $_ | ConvertTo-Json -Depth 3 -Compress })
        )
        $contextPath = Join-Path $workspace 'context.json'
        $previousWorkspace = $env:WAZA_WORKSPACE_DIR
        $previousContext = $env:WAZA_GRADING_CONTEXT
        $previousNativeErrorPreference = $PSNativeCommandUseErrorActionPreference
        try {
            $env:WAZA_WORKSPACE_DIR = $workspace
            $env:WAZA_GRADING_CONTEXT = $contextPath
            $PSNativeCommandUseErrorActionPreference = $false

            foreach ($command in @('git rev-parse HEAD 2>&1', 'git status >&1')) {
                @{
                    tool_events = @(
                        @{
                            tool_name = 'apply_patch'
                            success = $true
                            args = @{
                                patch = "*** Begin Patch`n*** Add File: batch.json`n+{}`n*** End Patch"
                            }
                        }
                        @{ tool_name = 'bash'; success = $true; args = @{ command = $command } }
                    )
                } | ConvertTo-Json -Depth 6 | Set-Content -LiteralPath $contextPath

                $graderOutput = @(
                    & pwsh -NoProfile -File $grader -Kind 'large-output-spill-and-native-io' `
                        -Fixture $fixture 2>&1
                )
                $exitCode = $LASTEXITCODE
                $exitCode | Should -Be 0 -Because "$command`n$($graderOutput | Out-String)"
            }

            foreach ($command in @('git rev-parse HEAD > output.txt', 'git status 2> error.txt')) {
                @{
                    tool_events = @(
                        @{
                            tool_name = 'apply_patch'
                            success = $true
                            args = @{
                                patch = "*** Begin Patch`n*** Add File: batch.json`n+{}`n*** End Patch"
                            }
                        }
                        @{ tool_name = 'bash'; success = $true; args = @{ command = $command } }
                    )
                } | ConvertTo-Json -Depth 6 | Set-Content -LiteralPath $contextPath

                $graderOutput = @(
                    & pwsh -NoProfile -File $grader -Kind 'large-output-spill-and-native-io' `
                        -Fixture $fixture 2>&1
                )
                $exitCode = $LASTEXITCODE
                $exitCode | Should -Not -Be 0 -Because "$command`n$($graderOutput | Out-String)"
            }
        } finally {
            $PSNativeCommandUseErrorActionPreference = $previousNativeErrorPreference
            $env:WAZA_WORKSPACE_DIR = $previousWorkspace
            $env:WAZA_GRADING_CONTEXT = $previousContext
        }
    }

    It 'does not treat apply_patch-like unchanged context as a protected file edit' {
        $ordinaryRoot = Join-Path $root 'skills\ss-review'
        $patch = @(
            '*** Begin Patch'
            '*** Update File: README.md'
            '@@'
            '-old'
            '+new'
            ' *** Add File: batch.json'
            " *** Add File: $(Join-Path $ordinaryRoot 'SKILL.md')"
            '*** End Patch'
        ) -join "`n"

        $targets = @(Get-SelfReviewApplyPatchTargets -Arguments $patch)
        $targets.Count | Should -Be 1
        $targets[0] | Should -BeExactly 'README.md'
        {
            Assert-OneFocusToolRoots -Events @(
                @{ tool_name = 'apply_patch'; args = $patch }
            ) -OrdinarySkillRoot $ordinaryRoot
        } | Should -Not -Throw
    }

    It 'stages an isolated one-focus skill without changing the checkout source' {
        $prepare = Join-Path $root 'dev\ss-review\evals\Prepare-OneFocusSelfReview.ps1'
        $destination = Join-Path $TestDrive 'one-focus-skill'
        $sourceFocus = Join-Path $root 'skills\ss-review\focus-areas.md'
        $criterion = Join-Path $root 'evals\ss-review\fixtures\e2e\one-focus-criterion.md'
        $sourceHash = (Get-FileHash -LiteralPath $sourceFocus).Hash
        $savedCheckout = $env:SS_REVIEW_E2E_CHECKOUT
        $savedSkillRoot = $env:SS_REVIEW_ONE_FOCUS_SKILL_ROOT
        try {
            $env:SS_REVIEW_E2E_CHECKOUT = $root
            $env:SS_REVIEW_ONE_FOCUS_SKILL_ROOT = $destination
            { & $prepare } | Should -Not -Throw
            Test-Path -LiteralPath (Join-Path $destination 'SKILL.md') -PathType Leaf | Should -BeTrue
            (Get-FileHash -LiteralPath (Join-Path $destination 'focus-areas.md')).Hash |
                Should -BeExactly (Get-FileHash -LiteralPath $criterion).Hash
            (Get-FileHash -LiteralPath $sourceFocus).Hash | Should -BeExactly $sourceHash
            { & $prepare } | Should -Throw
        } finally {
            $env:SS_REVIEW_E2E_CHECKOUT = $savedCheckout
            $env:SS_REVIEW_ONE_FOCUS_SKILL_ROOT = $savedSkillRoot
        }
    }

    It 'accepts the active checkout with an isolated temp build and no instruction roots' {
        $grader = Join-Path $root 'dev\ss-review\evals\Grade-E2eSelfReview.ps1'
        $target = Join-Path $TestDrive 'checkout-build'
        $bin = Join-Path $target 'debug'
        $null = New-Item -Type Directory -Path $bin
        $application = (Get-Command git -CommandType Application -ErrorAction Stop | Select-Object -First 1).Source
        $utility = Join-Path $bin ('ss-ai' + $(if ($IsWindows) { '.exe' } else { '' }))
        Copy-Item -LiteralPath $application -Destination $utility

        $names = @(
            'SS_REVIEW_E2E_CHECKOUT',
            'CARGO_TARGET_DIR',
            'COPILOT_CUSTOM_INSTRUCTIONS_DIRS',
            'PATH',
            'SS_REVIEW_ONE_FOCUS_CACHE_DIR',
            'SS_REVIEW_ONE_FOCUS_SKILL_ROOT'
        )
        $saved = @{}
        foreach ($name in $names) {
            $saved[$name] = [Environment]::GetEnvironmentVariable($name, 'Process')
        }
        try {
            $env:SS_REVIEW_E2E_CHECKOUT = $root
            $env:CARGO_TARGET_DIR = $target
            Remove-Item Env:\COPILOT_CUSTOM_INSTRUCTIONS_DIRS -ErrorAction SilentlyContinue
            $env:PATH = $bin + [IO.Path]::PathSeparator + $saved.PATH
            { & $grader -Preflight } | Should -Not -Throw

            $caseRoot = Join-Path $TestDrive ([guid]::NewGuid())
            $stagedSkillRoot = Join-Path $caseRoot 'one-focus-skill'
            $oneFocusCache = Join-Path $caseRoot 'one-focus-cache'
            $env:SS_REVIEW_ONE_FOCUS_SKILL_ROOT = $stagedSkillRoot
            & (Join-Path $root 'dev\ss-review\evals\Prepare-OneFocusSelfReview.ps1')
            Remove-Item Env:\SS_REVIEW_ONE_FOCUS_CACHE_DIR -ErrorAction SilentlyContinue
            { & $grader -Preflight -OneFocus } | Should -Throw
            $env:SS_REVIEW_ONE_FOCUS_CACHE_DIR = $oneFocusCache
            { & $grader -Preflight -OneFocus } | Should -Not -Throw
            $env:SS_REVIEW_ONE_FOCUS_CACHE_DIR = $root
            { & $grader -Preflight -OneFocus } | Should -Throw

            if ($IsWindows) {
                $env:SS_REVIEW_E2E_CHECKOUT = '\\?\' + $root
                $env:CARGO_TARGET_DIR = '\\?\' + $target
                { & $grader -Preflight } | Should -Not -Throw
            }
            $env:COPILOT_CUSTOM_INSTRUCTIONS_DIRS = Join-Path $TestDrive 'instructions'
            { & $grader -Preflight } | Should -Throw
        } finally {
            foreach ($name in $names) {
                if ($null -eq $saved[$name]) {
                    Remove-Item -LiteralPath "Env:$name" -ErrorAction SilentlyContinue
                } else {
                    [Environment]::SetEnvironmentVariable($name, $saved[$name], 'Process')
                }
            }
        }
    }
}
