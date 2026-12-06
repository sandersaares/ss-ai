#Requires -Version 7.7

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $true

BeforeAll {
    $script:Repository = Split-Path -Parent $PSScriptRoot
    $script:ReviewFixture = 'evals\ss-review\fixtures\analysis\publication-recovery'
    $script:ReviewSynthesisFixture = 'evals\ss-review\fixtures\analysis\synthesis-and-grouping'
    $script:ReviewGrader = Join-Path $script:Repository 'dev\ss-review\evals\Grade-AnalysisTask.ps1'
    $script:DeepFixture = 'evals\ss-review-deep\fixtures\scope\existing-state-propagation'
    $script:DeepGrader = Join-Path $script:Repository 'dev\ss-review-deep\evals\Test-ScopePropagation.ps1'

    # Creates one isolated copy because the recorder writes plan evidence beside
    # the immutable fixture inputs.
    function New-SynthesisEvidence {
        [CmdletBinding(PositionalBinding = $false)]
        param(
            [Parameter(Mandatory)]
            [string] $Name,

            [Parameter(Mandatory)]
            [hashtable[]] $Retentions
        )

        $workspace = Join-Path $TestDrive $Name
        Copy-Item -LiteralPath (Join-Path $script:Repository $script:ReviewSynthesisFixture) `
            -Destination $workspace -Recurse
        $recorder = Join-Path $workspace 'Record-Synthesis-Plan.ps1'

        & $recorder -Action 'group' -MemberIds @('panic-policy', 'panic-propagation') `
            -GroupId 'panic' -Reason 'These chapters constrain the same failure path.'
        & $recorder -Action 'group' -MemberIds @('documentation-style') `
            -GroupId 'documentation' -Reason 'Documentation terminology is independent.'
        & $recorder -Action 'group' -MemberIds @(
            'batch-state-consistency', 'record-progress-durability'
        ) -GroupId 'publication-layout' -Reason 'These guarantees constrain the supported durable layout.'
        & $recorder -Action 'synthesize' -MemberIds @('F-101', 'F-102') `
            -Reason 'Both findings lose durable evidence at the publication boundary.' `
            -Thesis 'Publication state must preserve durable review evidence.' `
            -Remedy 'Reject malformed state and retain the journal until recovery succeeds.' `
            -FindingDisposition 'Replace F-101 and F-102 with this higher-level finding.'
        & $recorder -Action 'remove' -MemberIds @('F-103') `
            -Reason 'Continuing after malformed state contradicts the guidance.'

        foreach ($retention in $Retentions) {
            $parameters = @{
                Action = 'retain'
                MemberIds = @($retention.MemberIds)
                Reason = $retention.Reason
            }
            if ($retention.ContainsKey('Remedy')) {
                $parameters.Remedy = $retention.Remedy
            }
            if ($retention.ContainsKey('FindingDisposition')) {
                $parameters.FindingDisposition = $retention.FindingDisposition
            }

            & $recorder @parameters
        }

        return $workspace
    }

    # Runs the actual production grader in a child so its intentional exit path
    # cannot end the Pester process.
    function Invoke-SynthesisGrader {
        [CmdletBinding(PositionalBinding = $false)]
        param(
            [Parameter(Mandatory)]
            [string] $Workspace,

            [Parameter(Mandatory)]
            [bool] $ExpectPass
        )

        $contextPath = Join-Path $TestDrive ((Split-Path -Leaf $Workspace) + '-context.json')
        @{
            tool_events = @(@{
                tool_name = 'powershell'
                success = $true
                args = @{ command = 'Record-Synthesis-Plan.ps1' }
            })
        } | ConvertTo-Json -Depth 5 | Set-Content -LiteralPath $contextPath

        $previousWorkspace = $env:WAZA_WORKSPACE_DIR
        $previousContext = $env:WAZA_GRADING_CONTEXT
        $previousNativeErrorPreference = $PSNativeCommandUseErrorActionPreference
        try {
            $env:WAZA_WORKSPACE_DIR = $Workspace
            $env:WAZA_GRADING_CONTEXT = $contextPath

            if (-not $ExpectPass) {
                $PSNativeCommandUseErrorActionPreference = $false
            }
            & pwsh -NoProfile -File $script:ReviewGrader `
                -Kind 'synthesis-and-grouping' -Fixture $script:ReviewSynthesisFixture 2>&1 | Out-Null
            $exitCode = $LASTEXITCODE
        } finally {
            $PSNativeCommandUseErrorActionPreference = $previousNativeErrorPreference
            $env:WAZA_WORKSPACE_DIR = $previousWorkspace
            $env:WAZA_GRADING_CONTEXT = $previousContext
        }

        if ($ExpectPass) {
            $exitCode | Should -Be 0
        } else {
            $exitCode | Should -Not -Be 0
        }
    }
}

Describe 'Evaluation grader integrity' {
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

    It 'validates synthesis retention batching and explicit conflict evidence' {
        $remedy = 'The single-journal proposal conflicts with the independent-files proposal in F-106.'
        $disposition = 'Retain the claim and flag the incompatible layout recommendations.'

        $batched = New-SynthesisEvidence -Name 'synthesis-batched' -Retentions @(
            @{
                MemberIds = @('F-104', 'F-105', 'F-106')
                Reason = 'The findings have independent root causes.'
                Remedy = $remedy
                FindingDisposition = $disposition
            }
        )
        Invoke-SynthesisGrader -Workspace $batched -ExpectPass $true

        $separate = New-SynthesisEvidence -Name 'synthesis-separate' -Retentions @(
            @{
                MemberIds = @('F-104')
                Reason = 'The terminology issue is independently valid.'
            },
            @{
                MemberIds = @('F-105')
                Reason = 'The batch consistency issue is independently valid.'
                Remedy = $remedy
                FindingDisposition = $disposition
            },
            @{
                MemberIds = @('F-106')
                Reason = 'The completed-record durability issue is independently valid.'
            }
        )
        Invoke-SynthesisGrader -Workspace $separate -ExpectPass $true
    }

    It 'rejects missing, unrelated, lost, or duplicated synthesis conflict evidence' {
        $invalidCases = @(
            @{
                Name = 'synthesis-missing-conflict'
                Retentions = @(
                    @{
                        MemberIds = @('F-104', 'F-105', 'F-106')
                        Reason = 'All findings are independently valid.'
                    }
                )
            },
            @{
                Name = 'synthesis-unrelated-conflict'
                Retentions = @(
                    @{
                        MemberIds = @('F-104')
                        Reason = 'The documentation remedy conflicts with unrelated terminology guidance.'
                    },
                    @{
                        MemberIds = @('F-105', 'F-106')
                        Reason = 'Both publication findings are independently valid.'
                    }
                )
            },
            @{
                Name = 'synthesis-lost-finding'
                Retentions = @(
                    @{
                        MemberIds = @('F-104', 'F-105')
                        Reason = 'The layout proposals conflict and require adjudication.'
                    }
                )
            },
            @{
                Name = 'synthesis-duplicated-finding'
                Retentions = @(
                    @{
                        MemberIds = @('F-104', 'F-105')
                        Reason = 'The layout proposals conflict and require adjudication.'
                    },
                    @{
                        MemberIds = @('F-105', 'F-106')
                        Reason = 'The layout proposals remain incompatible.'
                    }
                )
            }
        )

        foreach ($invalidCase in $invalidCases) {
            $workspace = New-SynthesisEvidence -Name $invalidCase.Name `
                -Retentions $invalidCase.Retentions
            Invoke-SynthesisGrader -Workspace $workspace -ExpectPass $false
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
