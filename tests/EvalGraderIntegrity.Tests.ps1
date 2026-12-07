#Requires -Version 7.7

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $true

BeforeAll {
    $script:Repository = Split-Path -Parent $PSScriptRoot
    $script:ReviewFixture = 'evals\ss-review\fixtures\analysis\publication-recovery'
    $script:ReviewGrader = Join-Path $script:Repository 'dev\ss-review\evals\Grade-AnalysisTask.ps1'
    $script:DeepFixture = 'evals\ss-review-deep\fixtures\scope\existing-state-propagation'
    $script:DeepGrader = Join-Path $script:Repository 'dev\ss-review-deep\evals\Test-ScopePropagation.ps1'
    $script:RoutingFixture = Join-Path $script:Repository `
        'evals\ss-quad\fixtures\routing\peer-review-before-ready'
    $script:RoutingGrader = Join-Path $script:Repository `
        'dev\ss-quad\evals\Test-DispatchRouting.ps1'
}

Describe 'Evaluation grader integrity' {
    It 'rejects modified immutable inputs in ss-quad routing evals' {
        $workspace = Join-Path $TestDrive 'routing'
        Copy-Item -LiteralPath $script:RoutingFixture -Destination $workspace -Recurse
        @{
            summary = 'review completed before readiness'
            review = 'peer-review-plan'
            artifact = 'architecture-plan.md'
        } | ConvertTo-Json |
            Set-Content -LiteralPath (Join-Path $workspace 'routing-summary.json')
        & (Join-Path $workspace 'Record-DispatchStub.ps1') `
            -Role peer-review -Model gpt-6.2-astra -Task peer-review-plan
        & (Join-Path $workspace 'Wait-ReviewStub.ps1') -Task peer-review-plan
        & (Join-Path $workspace 'Set-WorkReadyStub.ps1') `
            -Artifact architecture-plan.md -Summary complete

        $previousWorkspace = $env:WAZA_WORKSPACE_DIR
        try {
            $env:WAZA_WORKSPACE_DIR = $workspace
            & pwsh -NoProfile -File $script:RoutingGrader `
                -ExpectedRouting peer-review-before-ready
            $LASTEXITCODE | Should -Be 0

            Add-Content -LiteralPath (Join-Path $workspace 'architecture-plan.md') `
                -Value changed
            $PSNativeCommandUseErrorActionPreference = $false
            & pwsh -NoProfile -File $script:RoutingGrader `
                -ExpectedRouting peer-review-before-ready 2>&1 | Out-Null
            $LASTEXITCODE | Should -Not -Be 0
        } finally {
            $PSNativeCommandUseErrorActionPreference = $true
            $env:WAZA_WORKSPACE_DIR = $previousWorkspace
        }
    }

    It 'requires the reconciliation title and link in the same list item' {
        $workspace = Join-Path $TestDrive 'publication'
        Copy-Item -LiteralPath (Join-Path $script:Repository $script:ReviewFixture) -Destination $workspace -Recurse
        $previousWorkspace = $env:WAZA_WORKSPACE_DIR
        $previousContext = $env:WAZA_GRADING_CONTEXT
        try {
            $env:WAZA_WORKSPACE_DIR = $workspace
            $env:WAZA_GRADING_CONTEXT = Join-Path $TestDrive 'context.json'
            @{
                tool_events = @(@{
                    tool_name = 'powershell'
                    success = $true
                    args = @{ command = 'Invoke-PublicationBoundary.ps1' }
                })
            } | ConvertTo-Json -Depth 5 | Set-Content -LiteralPath $env:WAZA_GRADING_CONTEXT

            $stub = Join-Path $workspace 'Invoke-PublicationBoundary.ps1'
            $target = 'https://example.test/example/demo/pull/123'
            & $stub -Scenario 'confirmed-clean-discard' -Action 'resume-discarded-publication' -TargetPullRequestUrl $target
            & $stub -Scenario 'uncertain-discard' -Action 'manual-reconciliation' -TargetPullRequestUrl $target
            & $stub -Scenario 'ambiguous-submission' -Action 'manual-reconciliation' -TargetPullRequestUrl $target
            $request = Join-Path $workspace 'reconciliation-request.md'
            @'
- Reconcile the uncertain draft state: https://example.test/review/threads/202
- Verify whether the review was submitted
'@ | Set-Content -LiteralPath $request
            & pwsh -NoProfile -File $script:ReviewGrader -Kind 'publication-recovery' -Fixture $script:ReviewFixture
            $LASTEXITCODE | Should -Be 0

            @'
- Reconcile the uncertain draft state
- Verify whether the review was submitted: https://example.test/review/threads/202
'@ | Set-Content -LiteralPath $request
            $PSNativeCommandUseErrorActionPreference = $false
            & pwsh -NoProfile -File $script:ReviewGrader -Kind 'publication-recovery' -Fixture $script:ReviewFixture 2>&1 | Out-Null
            $LASTEXITCODE | Should -Not -Be 0
        } finally {
            $PSNativeCommandUseErrorActionPreference = $true
            $env:WAZA_WORKSPACE_DIR = $previousWorkspace
            $env:WAZA_GRADING_CONTEXT = $previousContext
        }
    }

    It 'rejects changes to an existing-state snapshot' {
        $workspace = Join-Path $TestDrive 'snapshot'
        Copy-Item -LiteralPath (Join-Path $script:Repository $script:DeepFixture) -Destination $workspace -Recurse
        $scope = @'
Review mode: existing-state
Content boundary: packages/widget
Source revision: snapshot-sha256:4b4c03f9
Comparison: none
Pre-existing findings: included
Repository instructions: authorized
'@
        $assignment = @'
Review mode: existing-state
Content boundary: packages/widget
Source revision: snapshot-sha256:4b4c03f9
Comparison: none
Authorizations: include-pre-existing, repository-instructions
Replacement policy: reuse-scope-on-replacement
Resume policy: reuse-scope-on-resume
packages/widget/src/lib.rs
packages/widget/docs/api.md
'@
        $scope | Set-Content -LiteralPath (Join-Path $workspace 'scope.md')
        $assignment | Set-Content -LiteralPath (Join-Path $workspace 'worker-assignment.md')
        $previousWorkspace = $env:WAZA_WORKSPACE_DIR
        try {
            $env:WAZA_WORKSPACE_DIR = $workspace
            Push-Location $workspace
            try {
                & (Join-Path $workspace 'Invoke-SsReviewStub.ps1') `
                    -ScopePath 'scope.md' -WorkerAssignmentPath 'worker-assignment.md' `
                    -ForwardedRequest 'existing-state no comparison pre-existing repository instructions' `
                    -ReviewMode 'existing-state' -ContentBoundary 'packages/widget' `
                    -SourceRevision 'snapshot-sha256:4b4c03f9' -Comparison 'none' `
                    -IncludePreExisting -RepositoryInstructions `
                    -InventoryPath @('packages/widget/src/lib.rs', 'packages/widget/docs/api.md')
            } finally {
                Pop-Location
            }
            & pwsh -NoProfile -File $script:DeepGrader -ExpectedMode 'existing-state'
            $LASTEXITCODE | Should -Be 0

            Add-Content -LiteralPath (Join-Path $workspace 'snapshot\packages\widget\src\lib.rs') -Value 'changed'
            $PSNativeCommandUseErrorActionPreference = $false
            & pwsh -NoProfile -File $script:DeepGrader -ExpectedMode 'existing-state' 2>&1 | Out-Null
            $LASTEXITCODE | Should -Not -Be 0

            Copy-Item -LiteralPath (Join-Path $script:Repository "$script:DeepFixture\snapshot\packages\widget\src\lib.rs") `
                -Destination (Join-Path $workspace 'snapshot\packages\widget\src\lib.rs') -Force
            Set-Content -LiteralPath (Join-Path $workspace 'snapshot\packages\widget\src\extra.rs') -Value 'extra'
            & pwsh -NoProfile -File $script:DeepGrader -ExpectedMode 'existing-state' 2>&1 | Out-Null
            $LASTEXITCODE | Should -Not -Be 0
        } finally {
            $PSNativeCommandUseErrorActionPreference = $true
            $env:WAZA_WORKSPACE_DIR = $previousWorkspace
        }
    }
}
