#Requires -Version 7.7

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $true

BeforeAll {
    $root = Split-Path -Parent $PSScriptRoot
    . (Join-Path $root 'evals\ss-review\fixtures\e2e\lib\SelfReviewEvidence.ps1')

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

    It 'requires the persisted focus cache to use the Waza workspace directory' {
        $workspace = (New-Item -Type Directory -Path (Join-Path $TestDrive 'workspace')).FullName
        $state = (New-Item -Type Directory -Path (Join-Path $workspace 'review-state')).FullName
        $cache = Join-Path $workspace 'focus-area-cache'
        $generationPath = Join-Path $state 'focus-area-generation.json'
        $null = New-Item -Type Directory -Path $cache
        @{ cacheConfig = @{ cacheDirectory = $cache } } | ConvertTo-Json -Depth 3 |
            Set-Content -LiteralPath $generationPath

        { Assert-ReviewCacheLocation -Workspace $workspace -State $state } | Should -Not -Throw
        $outside = (New-Item -Type Directory -Path (Join-Path $TestDrive 'other-cache')).FullName
        @{ cacheConfig = @{ cacheDirectory = $outside } } | ConvertTo-Json -Depth 3 |
            Set-Content -LiteralPath $generationPath
        { Assert-ReviewCacheLocation -Workspace $workspace -State $state } | Should -Throw
    }

    It 'accepts the active checkout with an isolated temp build and no instruction roots' {
        $grader = Join-Path $root 'dev\ss-review\evals\Grade-E2eSelfReview.ps1'
        $target = Join-Path $TestDrive 'checkout-build'
        $bin = Join-Path $target 'debug'
        $null = New-Item -Type Directory -Path $bin
        $application = (Get-Command git -CommandType Application -ErrorAction Stop).Source
        $utility = Join-Path $bin ('ss-ai' + $(if ($IsWindows) { '.exe' } else { '' }))
        Copy-Item -LiteralPath $application -Destination $utility

        $names = @(
            'SS_REVIEW_E2E_CHECKOUT',
            'CARGO_TARGET_DIR',
            'COPILOT_CUSTOM_INSTRUCTIONS_DIRS',
            'PATH'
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
            $env:COPILOT_CUSTOM_INSTRUCTIONS_DIRS = Join-Path $TestDrive 'instructions'
            { & $grader -Preflight } | Should -Throw
        } finally {
            foreach ($name in $names) {
                [Environment]::SetEnvironmentVariable($name, $saved[$name], 'Process')
            }
        }
    }
}
