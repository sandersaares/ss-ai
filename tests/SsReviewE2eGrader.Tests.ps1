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
        $workspace = Join-Path $TestDrive (
            'delivery workspace\' + [guid]::NewGuid().ToString('N')
        )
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

    It 'normalizes Markdown file URIs in the terminal user-facing delivery' {
        $context = Get-Content -LiteralPath $script:ContextPath -Raw |
            ConvertFrom-Json -AsHashtable
        $delivery = [string]$context.transcript[-1].content
        foreach ($path in @(
            (Join-Path $script:Workspace 'self-review-findings.md'),
            (Join-Path $script:Workspace 'content-overview.md'),
            (Join-Path $script:Workspace 'self-review-rendered\F1.md'),
            (Join-Path $script:Workspace 'self-review-rendered\F2.md')
        )) {
            $absolute = [IO.Path]::GetFullPath($path)
            $markdownUri = [Uri]::new($absolute).AbsoluteUri
            $delivery = $delivery.Replace(
                $absolute,
                "[$([IO.Path]::GetFileName($path))]($markdownUri)"
            )
        }
        $delivery | Should -Match 'file:///.*%20.*\.md'
        $context.transcript[-1].content = $delivery
        $context | ConvertTo-Json -Depth 20 |
            Set-Content -LiteralPath $script:ContextPath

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

    It 'binds synthesis and classification dispatches to native artifacts' {
        $state = Join-Path $TestDrive 'phase-dispatch'
        $required = @(
            'content-overview.md',
            'findings.json',
            'review-work\manifest.json',
            'scope.md'
        ) | ForEach-Object { Join-Path $state $_ }
        foreach ($path in $required) {
            $null = New-Item -ItemType Directory -Force `
                -Path (Split-Path -Parent $path)
            [IO.File]::WriteAllText($path, 'fixture')
        }
        $assignment = Join-Path $state 'classification\assignment.json'
        $null = New-Item -ItemType Directory -Force -Path (Split-Path -Parent $assignment)
        [IO.File]::WriteAllText($assignment, '{}')
        $prompt = "Use $(@($required | ForEach-Object {
            [IO.Path]::GetFullPath($_)
        }) -join ' and ')."
        $events = @(
            @{
                success = $true
                tool_name = 'task'
                args = @{
                    agent_type = 'ss-review-prep'
                    reasoning_effort = 'medium'
                    context_tier = 'long_context'
                    name = 'arbitrary-synthesis-name'
                    prompt = $prompt
                }
            },
            @{
                success = $true
                tool_name = 'powershell'
                args = @{ command = 'prepare-classification-shards' }
                result = @{
                    content = (@{
                        assignmentPath = $assignment
                        dispatchPrompt = 'native-classification-bootstrap'
                    } | ConvertTo-Json -Compress)
                }
            },
            @{
                success = $true
                tool_name = 'task'
                args = @{
                    agent_type = 'ss-review-prep'
                    reasoning_effort = 'medium'
                    name = 'arbitrary-classification-name'
                    prompt = 'native-classification-bootstrap'
                }
            }
        )
        {
            Assert-ReviewPhaseDispatch `
                -Events $events `
                -State $state `
                -ClassificationAssignmentPaths @($assignment)
        } | Should -Not -Throw
        $events[2].args.prompt = 'coordinator-authored prompt'
        {
            Assert-ReviewPhaseDispatch `
                -Events $events `
                -State $state `
                -ClassificationAssignmentPaths @($assignment)
        } | Should -Throw '*native assignments*'
    }
}
