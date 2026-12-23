#Requires -Version 7.6

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $true

BeforeAll {
    $root = Split-Path -Parent $PSScriptRoot
    . (Join-Path $root 'dev\ss-review\evals\lib\SelfReviewEvidence.ps1')
}

Describe 'ss-review self-review delivery grader' {
    BeforeEach {
        $workspace = Join-Path $TestDrive ([guid]::NewGuid().ToString('N'))
        Copy-Item -LiteralPath (
            Join-Path $root 'evals\ss-review\fixtures\analysis\self-review-delivery'
        ) -Destination $workspace -Recurse
        $utility = (Get-Command ss-ai -CommandType Application -ErrorAction Stop |
            Select-Object -First 1).Source
        $receipt = @(& $utility workflow prepare-markdown `
            --path (Join-Path $workspace 'findings.json') `
            --policy-decisions-path (Join-Path $workspace 'audit-decisions.json') `
            --output-directory (Join-Path $workspace 'self-review-rendered') `
            --destination tracker `
            --combined-path (Join-Path $workspace 'self-review-findings.md')) |
            ConvertFrom-Json -AsHashtable
        $contextPath = Join-Path $workspace 'grading-context.json'
        $response = @(
            "Combined report: $($receipt.combinedPath)"
            "Scope: $([IO.Path]::GetFullPath((Join-Path $workspace 'content-overview.md')))"
            "Findings: $(@($receipt.findings | ForEach-Object {
                "$($_.findingId) $($_.path)"
            }) -join '; ')"
        ) -join "`n"
        @{
            transcript = @(
                @{ type = 'assistant.message'; content = 'Preparing delivery.' }
                @{ type = 'tool.execution_start'; tool_name = 'powershell' }
                @{ type = 'assistant.message'; content = $response }
            )
            tool_events = @()
        } | ConvertTo-Json -Depth 20 | Set-Content -LiteralPath $contextPath
        $script:Workspace = $workspace
        $script:ContextPath = $contextPath
    }

    It 'grades native artifacts and the terminal user-facing delivery' {
        $savedWorkspace = $env:WAZA_WORKSPACE_DIR
        $savedContext = $env:WAZA_GRADING_CONTEXT
        try {
            $env:WAZA_WORKSPACE_DIR = $script:Workspace
            $env:WAZA_GRADING_CONTEXT = $script:ContextPath
            {
                & (Join-Path $root `
                    'dev\ss-review\evals\Grade-SelfReviewDeliveryTask.ps1')
            } | Should -Not -Throw
        } finally {
            $env:WAZA_WORKSPACE_DIR = $savedWorkspace
            $env:WAZA_GRADING_CONTEXT = $savedContext
        }
    }

    It 'rejects a response that omits rendered finding delivery' {
        @{
            transcript = @(@{
                type = 'assistant.message'
                content = 'The review is complete.'
            })
            tool_events = @()
        } | ConvertTo-Json -Depth 10 | Set-Content -LiteralPath $script:ContextPath

        $savedWorkspace = $env:WAZA_WORKSPACE_DIR
        $savedContext = $env:WAZA_GRADING_CONTEXT
        try {
            $env:WAZA_WORKSPACE_DIR = $script:Workspace
            $env:WAZA_GRADING_CONTEXT = $script:ContextPath
            {
                & (Join-Path $root `
                    'dev\ss-review\evals\Grade-SelfReviewDeliveryTask.ps1')
            } | Should -Throw
        } finally {
            $env:WAZA_WORKSPACE_DIR = $savedWorkspace
            $env:WAZA_GRADING_CONTEXT = $savedContext
        }
    }
}
