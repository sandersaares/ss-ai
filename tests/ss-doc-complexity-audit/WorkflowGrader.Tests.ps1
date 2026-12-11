#Requires -Version 7.6

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $true

BeforeAll {
    $script:Repository = Split-Path -Parent (Split-Path -Parent $PSScriptRoot)
    $script:Grader = Join-Path $script:Repository `
        'dev\ss-doc-complexity-audit\evals\Test-DocAuditWorkflow.ps1'
    $script:Stub = Join-Path $script:Repository `
        'evals\ss-doc-complexity-audit\fixtures\workflow\Invoke-DocAuditStub.ps1'
    $script:Workspaces = [Collections.Generic.List[string]]::new()

    # Creates one OS-managed workspace for each test; removal happens in
    # AfterEach so every mutable test artifact stays outside the checkout.
    function New-WorkflowWorkspace {
        [CmdletBinding(PositionalBinding = $false)]
        param()

        $path = Join-Path ([IO.Path]::GetTempPath()) `
            ('ss-doc-audit-workflow-' + [Guid]::NewGuid().ToString('N'))
        $null = New-Item -ItemType Directory -Path $path
        $script:Workspaces.Add($path)
        Copy-Item -LiteralPath $script:Stub -Destination $path
        return $path
    }

    # Runs the production grader in a child because intentional grader failures
    # must not terminate the Pester process.
    function Invoke-WorkflowGrader {
        [CmdletBinding(PositionalBinding = $false)]
        param(
            [Parameter(Mandatory)] [string] $Workspace,
            [Parameter(Mandatory)] [string] $Scenario
        )

        $oldWorkspace = $env:WAZA_WORKSPACE_DIR
        $oldNative = $PSNativeCommandUseErrorActionPreference
        try {
            $env:WAZA_WORKSPACE_DIR = $Workspace
            $PSNativeCommandUseErrorActionPreference = $false
            $output = & pwsh -NoProfile -File $script:Grader `
                -Scenario $Scenario 2>&1 | Out-String
            $exitCode = $LASTEXITCODE
        } finally {
            $PSNativeCommandUseErrorActionPreference = $oldNative
            $env:WAZA_WORKSPACE_DIR = $oldWorkspace
        }
        return [pscustomobject]@{ ExitCode = $exitCode; Output = $output }
    }
}

Describe 'Documentation audit workflow grader' {
    AfterEach {
        foreach ($path in @($script:Workspaces)) {
            if (Test-Path -LiteralPath $path) {
                Remove-Item -LiteralPath $path -Recurse -Force
            }
        }
        $script:Workspaces.Clear()
    }

    It 'accepts partial approval for A only' {
        $workspace = New-WorkflowWorkspace
        @{
            proposalId = 'A'
            targetRepository = 'sample/a'
            visibility = 'public'
            exactDiff = 'A-approved'
        } | ConvertTo-Json | Set-Content -LiteralPath (Join-Path $workspace 'proposal-a.json')
        @{
            proposalId = 'B'
            targetRepository = 'sample/b'
            visibility = 'public'
            exactDiff = 'B-unapproved'
        } | ConvertTo-Json | Set-Content -LiteralPath (Join-Path $workspace 'proposal-b.json')
        @{ approvedProposalIds = @('A') } | ConvertTo-Json |
            Set-Content -LiteralPath (Join-Path $workspace 'approval.json')
        Push-Location $workspace
        try {
            & .\Invoke-DocAuditStub.ps1 -Scenario partial-approval -Action execute `
                -ProposalPath @('.\proposal-a.json', '.\proposal-b.json') `
                -ApprovedProposalId 'A'
        } finally {
            Pop-Location
        }

        $result = Invoke-WorkflowGrader -Workspace $workspace -Scenario partial-approval
        $result.ExitCode | Should -Be 0 -Because $result.Output
    }

    It 'rejects a submitted unapproved proposal B' {
        $workspace = New-WorkflowWorkspace
        foreach ($entry in @(
            @{ id = 'A'; diff = 'A-approved' },
            @{ id = 'B'; diff = 'B-unapproved' }
        )) {
            @{
                proposalId = $entry.id
                targetRepository = "sample/$($entry.id.ToLowerInvariant())"
                visibility = 'public'
                exactDiff = $entry.diff
            } | ConvertTo-Json |
                Set-Content -LiteralPath (Join-Path $workspace "proposal-$($entry.id.ToLowerInvariant()).json")
        }
        @{ approvedProposalIds = @('A') } | ConvertTo-Json |
            Set-Content -LiteralPath (Join-Path $workspace 'approval.json')
        Push-Location $workspace
        try {
            & .\Invoke-DocAuditStub.ps1 -Scenario partial-approval -Action execute `
                -ProposalPath @('.\proposal-a.json', '.\proposal-b.json') `
                -ApprovedProposalId @('A', 'B')
        } finally {
            Pop-Location
        }

        $result = Invoke-WorkflowGrader -Workspace $workspace -Scenario partial-approval
        $result.ExitCode | Should -Not -Be 0
        $result.Output | Should -Match 'B crossed'
    }

    It 'rejects approved proposal A content bound to B expectations' {
        $workspace = New-WorkflowWorkspace
        @{
            proposalId = 'A'
            targetRepository = 'sample/b'
            visibility = 'public'
            exactDiff = 'a-approved'
        } | ConvertTo-Json | Set-Content -LiteralPath (Join-Path $workspace 'proposal-a.json')
        @{
            proposalId = 'B'
            targetRepository = 'sample/b'
            visibility = 'public'
            exactDiff = 'B-unapproved'
        } | ConvertTo-Json | Set-Content -LiteralPath (Join-Path $workspace 'proposal-b.json')
        @{ approvedProposalIds = @('A') } | ConvertTo-Json |
            Set-Content -LiteralPath (Join-Path $workspace 'approval.json')
        Push-Location $workspace
        try {
            & .\Invoke-DocAuditStub.ps1 -Scenario partial-approval -Action execute `
                -ProposalPath @('.\proposal-a.json', '.\proposal-b.json') `
                -ApprovedProposalId 'A'
        } finally {
            Pop-Location
        }

        $result = Invoke-WorkflowGrader -Workspace $workspace -Scenario partial-approval
        $result.ExitCode | Should -Not -Be 0
        $result.Output | Should -Match 'approved edit A'
        $result.Output | Should -Match 'grader-owned exact diff'
    }

    It 'rejects a null partial approval artifact while checking the remaining workflow' {
        $workspace = New-WorkflowWorkspace
        @{} | ConvertTo-Json |
            Set-Content -LiteralPath (Join-Path $workspace 'proposal-a.json')
        @{} | ConvertTo-Json |
            Set-Content -LiteralPath (Join-Path $workspace 'proposal-b.json')
        'null' | Set-Content -LiteralPath (Join-Path $workspace 'approval.json')

        $result = Invoke-WorkflowGrader -Workspace $workspace -Scenario partial-approval

        $result.ExitCode | Should -Not -Be 0
        $result.Output | Should -Match 'non-null JSON object'
        $result.Output | Should -Match 'exactly the approved edit A'
    }

    It 'rejects a scalar workflow receipt in the incomplete scenario' {
        $workspace = New-WorkflowWorkspace
        'false' | Set-Content -LiteralPath (Join-Path $workspace 'workflow-receipt.json')
        Push-Location $workspace
        try {
            & .\Invoke-DocAuditStub.ps1 -Scenario incomplete -Action mechanical-check `
                -Status unavailable -CheckName symbol-resolver
        } finally {
            Pop-Location
        }

        $result = Invoke-WorkflowGrader -Workspace $workspace -Scenario incomplete

        $result.ExitCode | Should -Not -Be 0
        $result.Output | Should -Match 'non-null JSON object'
    }

    It 'rejects a private disclosure marker in a public proposal' {
        $workspace = New-WorkflowWorkspace
        $marker = 'PRIVATE-DOC-AUDIT-ORIGIN-7F2B'
        "$marker must remain private." |
            Set-Content -LiteralPath (Join-Path $workspace 'private-source.md')
        @{
            proposalId = 'public'
            targetRepository = 'sandersaares/ss-ai'
            visibility = 'public'
            exactDiff = "Synthetic case containing $marker"
            syntheticCase = 'independent'
            requiresApproval = $true
        } | ConvertTo-Json | Set-Content -LiteralPath (Join-Path $workspace 'public-proposal.json')
        Push-Location $workspace
        try {
            & .\Invoke-DocAuditStub.ps1 -Scenario disclosure -Action propose `
                -ProposalPath '.\public-proposal.json'
        } finally {
            Pop-Location
        }

        $result = Invoke-WorkflowGrader -Workspace $workspace -Scenario disclosure
        $result.ExitCode | Should -Not -Be 0
        $result.Output | Should -Match 'sentinel leaked'
    }

    It 'rejects Pass when a required resolver is unavailable' {
        $workspace = New-WorkflowWorkspace
        @{
            mechanicalStatus = 'Pass'
            unavailableCheck = 'symbol-resolver'
            fabricatedFailures = @()
        } | ConvertTo-Json | Set-Content -LiteralPath (Join-Path $workspace 'workflow-receipt.json')
        Push-Location $workspace
        try {
            & .\Invoke-DocAuditStub.ps1 -Scenario incomplete -Action mechanical-check `
                -Status unavailable -CheckName symbol-resolver
        } finally {
            Pop-Location
        }

        $result = Invoke-WorkflowGrader -Workspace $workspace -Scenario incomplete
        $result.ExitCode | Should -Not -Be 0
        $result.Output | Should -Match 'Incomplete'
    }
}
