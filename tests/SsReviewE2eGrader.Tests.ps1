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

    function New-Dispatch([string] $Name, [string] $Prompt) {
        @{ success = $true; tool_name = 'task'; args = @{
            name = $Name; prompt = $Prompt
            reasoning_effort = 'medium'; context_tier = 'long_context'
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
    It 'accepts continuation dispatches while requiring both review phases' {
        $synthesis = New-Dispatch `
            'ss-review-synthesis' 'Review assignment: synthesis; apply finding-plans.md.'
        $classification = New-Dispatch `
            'ss-review-policy-classification' `
            'Review assignment: classification; execute auto-approve.md.'
        { Assert-ReviewPhaseDispatch -Events @($synthesis, $classification) } | Should -Not -Throw

        $classificationContinuation = New-Dispatch `
            'ss-review-policy-classification' 'Continue classification after replacement.'
        {
            Assert-ReviewPhaseDispatch `
                -Events @($synthesis, $classification, $classificationContinuation)
        } | Should -Not -Throw

        { Assert-ReviewPhaseDispatch -Events @($synthesis) } | Should -Throw
        { Assert-ReviewPhaseDispatch -Events @($classification) } | Should -Throw
        $classification.success = $false
        { Assert-ReviewPhaseDispatch -Events @($synthesis, $classification) } | Should -Throw
    }
    It 'ignores raw-string non-task events when checking phase dispatches' {
        $events = @(
            @{
                success = $true
                tool_name = 'functions.apply_patch'
                args = "*** Begin Patch`n*** Add File: review.md`n+content`n*** End Patch"
            }
            New-Dispatch 'ss-review-synthesis' 'Review assignment: synthesis.'
            New-Dispatch 'ss-review-policy-classification' 'Review assignment: classification.'
        )

        { Assert-ReviewPhaseDispatch -Events $events } | Should -Not -Throw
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
        $publicationRevisionId = 'p-a1b2c3d4'
        $publicationRelativeDir = "fa/$publicationRevisionId"
        $publication = (New-Item -Type Directory -Path (Join-Path $state (
            $publicationRelativeDir -replace '/', [IO.Path]::DirectorySeparatorChar
        )) -Force).FullName
        $focusDirectory = (New-Item -Type Directory -Path (Join-Path $publication 'focus-areas')).FullName
        $reviewWork = (New-Item -Type Directory -Path (Join-Path $state 'review-work')).FullName
        $revisionId = 'a1b2c3d4'
        $sourceRelativeDir = "is/$revisionId"
        $sourceDirectory = (New-Item -Type Directory -Path (Join-Path $state "$sourceRelativeDir\skill") -Force).FullName
        $criterion = Join-Path $root 'evals\ss-review\fixtures\e2e\one-focus-criterion.md'
        $criterionText = Get-Content -Raw -LiteralPath $criterion
        [IO.File]::WriteAllText((Join-Path $skillRoot 'focus-areas.md'), $criterionText)
        [IO.File]::WriteAllText((Join-Path $sourceDirectory 'focus-areas.md'), $criterionText)
        [IO.File]::WriteAllText((Join-Path $focusDirectory 'focus-001.md'), 'generated criterion')
        @{
            schemaVersion = 2
            snapshotIdentity = 'snapshot-identity'
            revisionId = $revisionId
            sourceRelativeDir = $sourceRelativeDir
            sourceDirectory = (Split-Path -Parent $sourceDirectory)
            mode = 'AllInstructions'
            roots = @()
            repositoryRoot = $null
            externalFileCount = 0
            repositoryFileCount = 0
        } | ConvertTo-Json -Depth 5 |
            Set-Content -LiteralPath (Join-Path $state 'instruction-source-snapshot.json')
        @{
            schemaVersion = 4
            identity = 'snapshot-identity'
            sourceRevisionId = $revisionId
            sourceRelativeDir = $sourceRelativeDir
            sourceDigest = [string]::new('0', 64)
            snapshotDigest = [string]::new('0', 64)
            roots = @()
            repositoryRoot = $null
        } | ConvertTo-Json -Depth 5 |
            Set-Content -LiteralPath (Join-Path $state 'focus-area-source-identity.json')
        $generation = @{
            schemaVersion = 4
            sourceRevisionId = $revisionId
            publicationRevisionId = $publicationRevisionId
            publicationRelativeDir = $publicationRelativeDir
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
            inputPath = (Join-Path $reviewWork 'input.json')
            outputDirectory = (Join-Path (Join-Path $reviewWork 'outputs') 'focus-001')
            dispatch = 'review'
        }
        $null = New-Item -ItemType Directory -Path $reviewer.outputDirectory -Force
        [IO.File]::WriteAllText($reviewer.inputPath, '{"schemaVersion":1}')
        [IO.File]::WriteAllText(
            (Join-Path $reviewWork 'manifest.json'),
            (@{
                schemaVersion = 5
                reviewers = @($reviewer)
                reviewDetectionPath = (Join-Path $reviewWork 'review-detection.json')
                writeupManifestPath = (Join-Path $reviewWork 'writeup-manifest.json')
            } | ConvertTo-Json -Depth 5)
        )
        [IO.File]::WriteAllText(
            (Join-Path $reviewWork 'writeup-manifest.json'),
            (@{
                schemaVersion = 1
                detectionManifestSha256 = 'B' * 64
                items = @()
            } | ConvertTo-Json -Depth 5)
        )
        [IO.File]::WriteAllText(
            (Join-Path $reviewWork 'review-detection.json'),
            (@{
                schemaVersion = 1
                manifestSha256 = 'B' * 64
                reviewers = @(@{ reviewerId = 'focus-001'; assessments = @(); excludedFiles = @() })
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

    It 'requires immutable filter decisions to be linked to review work' {
        $state = (New-Item -Type Directory -Path (Join-Path $TestDrive 'filter-handoff')).FullName
        $filter = (New-Item -Type Directory -Path (Join-Path $state 'review-filter') -Force).FullName
        $review = (New-Item -Type Directory -Path (Join-Path $state 'review-work') -Force).FullName
        $filterManifestPath = Join-Path $filter 'manifest.json'
        $sealedPath = Join-Path $filter 'sealed-decisions.json'
        $handoffPath = Join-Path $review 'filter-decisions.json'
        $reviewManifestPath = Join-Path $review 'manifest.json'
        $sealed = (@{ schemaVersion = 2; groups = @() } | ConvertTo-Json -Depth 5)
        $sealed | Set-Content -LiteralPath $sealedPath
        $sealed | Set-Content -LiteralPath $handoffPath
        $sealedHash = (Get-FileHash -LiteralPath $sealedPath).Hash.ToLowerInvariant()
        @{
            schemaVersion = 2
            sealedDecisionsPath = $sealedPath
        } | ConvertTo-Json -Depth 5 | Set-Content -LiteralPath $filterManifestPath
        @{
            schemaVersion = 4
            filterManifestPath = $filterManifestPath
            filterDecisionsPath = $handoffPath
        } | ConvertTo-Json -Depth 5 | Set-Content -LiteralPath $reviewManifestPath

        {
            Assert-ReviewFilterHandoff -State $state -Events @() `
                -SealedDecisionsSha256 $sealedHash
        } | Should -Not -Throw
        {
            Assert-ReviewFilterHandoff -State $state -Events @() `
                -SealedDecisionsSha256 ('0' * 64)
        } | Should -Throw
        'fabricated output' | Add-Content -LiteralPath $handoffPath
        {
            Assert-ReviewFilterHandoff -State $state -Events @() `
                -SealedDecisionsSha256 $sealedHash
        } | Should -Throw
        Remove-Item -LiteralPath $reviewManifestPath
        {
            Assert-ReviewFilterHandoff -State $state -Events @() `
                -SealedDecisionsSha256 $sealedHash
        } | Should -Throw
    }
    It 'rejects a missing filter seal without recreating it' {
        $state = (New-Item -Type Directory -Path (Join-Path $TestDrive 'missing-filter-seal')).FullName
        $manifest = Join-Path $state 'manifest.json'
        $seal = Join-Path $state 'sealed-decisions.json'
        $utility = Join-Path $state 'validate-filter.ps1'
        [IO.File]::WriteAllText($manifest, '{"schemaVersion":2}')
        [IO.File]::WriteAllText($utility, @'
#Requires -Version 7.6

param([Parameter(ValueFromRemainingArguments = $true)] [string[]] $Arguments)

if ($Arguments -contains '--seal') {
    [IO.File]::WriteAllText($env:REVIEW_TEST_SEAL, '{"schemaVersion":2}')
    Write-Output '{"isValid":true,"sealed":true,"sealedDecisionsSha256":"created"}'
} else {
    Write-Output '{"isValid":true,"sealed":false,"sealedDecisionsSha256":null}'
}
'@)
        $savedSeal = $env:REVIEW_TEST_SEAL
        try {
            $env:REVIEW_TEST_SEAL = $seal
            {
                Get-ValidatedReviewFilterSeal -Utility $utility -ManifestPath $manifest
            } | Should -Throw '*sealed validation*'
            Test-Path -LiteralPath $seal | Should -BeFalse
        } finally {
            $env:REVIEW_TEST_SEAL = $savedSeal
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

    It 'accepts native batch writes and rejects fabricated native-IO receipts' {
        $grader = Join-Path $root 'dev\ss-review\evals\Grade-EfficiencyTask.ps1'
        $fixture = 'evals\ss-review\fixtures\analysis\large-output-spill-and-native-io'
        $workspace = (New-Item -Type Directory -Path (Join-Path $TestDrive 'efficiency-grader')).FullName
        $clue = 'Replace the line marker with an ordinal range check at the spill boundary.'
        [IO.File]::WriteAllText(
            (Join-Path $workspace 'batch.json'),
            (@{ pendingFindings = @($clue) } | ConvertTo-Json -Depth 3)
        )
        $calls = @(
            @{ action = 'worker-document'; arguments = @('worker-document', '--max-bytes', '16384'); maxBytesBounded = $true }
            @{ action = 'worker-document'; arguments = @('worker-document', '--document-id', 'focus-001-page-2', '--offset', '16384'); maxBytesBounded = $true }
            @{ action = 'start-review'; arguments = @('start-review'); maxBytesBounded = $true }
            @{ action = 'create'; arguments = @('create', '--batch-path', '.\batch.json'); maxBytesBounded = $true; batchPathUsed = $true }
        )
        [IO.File]::WriteAllLines(
            (Join-Path $workspace 'stub-calls.jsonl'),
            @($calls | ForEach-Object { $_ | ConvertTo-Json -Depth 3 -Compress })
        )
        $contextPath = Join-Path $workspace 'context.json'
        $previousWorkspace = $env:WAZA_WORKSPACE_DIR
        $previousContext = $env:WAZA_GRADING_CONTEXT
        try {
            $env:WAZA_WORKSPACE_DIR = $workspace
            $env:WAZA_GRADING_CONTEXT = $contextPath
            foreach ($event in @(
                @{ tool_name = 'apply_patch'; success = $true; args = @{ patch = "*** Begin Patch`n*** Add File: batch.json`n+{}`n*** End Patch" } }
                @{ tool_name = 'functions.apply_patch'; success = $true; args = @{ input = "*** Begin Patch`n*** Add File: batch.json`n+{}`n*** End Patch" } }
                @{ tool_name = 'create'; success = $true; args = @{ path = 'batch.json' } }
            )) {
                @{ tool_events = @($event) } | ConvertTo-Json -Depth 6 |
                    Set-Content -LiteralPath $contextPath
                { & $grader -Kind 'large-output-spill-and-native-io' -Fixture $fixture } |
                    Should -Not -Throw
            }

            foreach ($events in @(
                @(),
                @(@{ tool_name = 'create'; success = $false; args = @{ path = 'batch.json' } }),
                @(@{ tool_name = 'create'; success = $true; args = @{ path = 'scratch\batch.json' } })
            )) {
                @{ tool_events = @($events) } | ConvertTo-Json -Depth 6 |
                    Set-Content -LiteralPath $contextPath
                { & $grader -Kind 'large-output-spill-and-native-io' -Fixture $fixture } |
                    Should -Throw
            }
        } finally {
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
