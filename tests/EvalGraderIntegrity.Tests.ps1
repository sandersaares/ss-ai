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
}

Describe 'ss-review real-binary grader integrity' {
    It 'grades a real native Phase 1 snapshot and inventory' {
        $fixture = Join-Path $script:Repository `
            'evals\ss-review\fixtures\continuation\preparation-overlap-with-recovery'
        $workspace = Join-Path $TestDrive 'phase1'
        Copy-Item -LiteralPath $fixture -Destination $workspace -Recurse
        & $script:SsAi workflow prepare-source `
            --session-state $workspace `
            --kind directorySnapshot `
            --source-root $workspace | Out-Null
        & $script:SsAi workflow build-file-inventory `
            --session-state $workspace `
            --mode existing-state `
            --include-path subject `
            --output-path (Join-Path $workspace 'file-inventory.json') | Out-Null
        & $script:SsAi workflow group-file-inventory `
            --inventory-path (Join-Path $workspace 'file-inventory.json') `
            --output-path (Join-Path $workspace 'file-inventory-grouped.json') | Out-Null
        'Subject snapshot overview.' |
            Set-Content -LiteralPath (Join-Path $workspace 'content-overview.md')

        $saved = $env:WAZA_WORKSPACE_DIR
        try {
            $env:WAZA_WORKSPACE_DIR = $workspace
            { & $script:StageGrader -Kind phase1-inventory `
                -Fixture 'evals/ss-review/fixtures/continuation/preparation-overlap-with-recovery' } |
                Should -Not -Throw
        } finally {
            $env:WAZA_WORKSPACE_DIR = $saved
        }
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
            { & $script:Phase2BGrader `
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

    It 'keeps executable simulation scripts outside ss-review fixtures' {
        $fixtureRoot = Join-Path $script:Repository 'evals\ss-review\fixtures'
        $outsideSubject = @(
            Get-ChildItem -LiteralPath $fixtureRoot -Recurse -File |
                Where-Object {
                    $_.Extension -in @('.ps1', '.psm1') -and
                    $_.FullName -notmatch '[\\/]subject[\\/]'
                }
        )
        $outsideSubject | Should -BeNullOrEmpty
    }
}
