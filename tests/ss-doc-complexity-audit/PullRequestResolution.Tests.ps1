#Requires -Version 7.6

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $true

BeforeAll {
    $script:Repository = Split-Path -Parent (Split-Path -Parent $PSScriptRoot)
    $script:Resolver = Join-Path $script:Repository `
        'skills\ss-doc-complexity-audit\scripts\Resolve-PullRequest.ps1'
    $script:Library = Join-Path $script:Repository `
        'skills\ss-doc-complexity-audit\scripts\lib\PullRequestResolution.ps1'
    $script:Workspaces = [Collections.Generic.List[string]]::new()
    . $script:Library

    # Creates each temporary Git repository outside the checkout so provider
    # resolution exercises remotes without changing worktree state.
    function New-ResolutionWorkspace {
        [CmdletBinding(PositionalBinding = $false)]
        param()

        $path = Join-Path ([IO.Path]::GetTempPath()) `
            ('ss-doc-audit-pr-' + [Guid]::NewGuid().ToString('N'))
        $null = New-Item -ItemType Directory -Path $path
        $script:Workspaces.Add($path)
        git -C $path init --quiet
        return $path
    }
}

Describe 'Documentation audit pull request resolution' {
    AfterEach {
        foreach ($path in @($script:Workspaces)) {
            if (Test-Path -LiteralPath $path) {
                Remove-Item -LiteralPath $path -Recurse -Force
            }
        }
        $script:Workspaces.Clear()
    }

    It 'parses a GitHub pull request URL' {
        $coordinates = Get-DocAuditPullRequestCoordinates `
            -Url 'https://github.com/example/project/pull/123'
        $coordinates.provider | Should -BeExactly 'gitHub'
        $coordinates.repositoryIdentity | Should -BeExactly 'example/project'
        $coordinates.pullRequestId | Should -Be 123
    }

    It 'parses an Azure DevOps pull request URL' {
        $coordinates = Get-DocAuditPullRequestCoordinates `
            -Url 'https://dev.azure.com/example/Docs/_git/guide/pullrequest/9'
        $coordinates.provider | Should -BeExactly 'azureDevOps'
        $coordinates.repositoryIdentity | Should -BeExactly 'example/Docs/guide'
        $coordinates.pullRequestId | Should -Be 9
    }

    It 'resolves provider endpoints to merge-base comparison mode' {
        $workspace = New-ResolutionWorkspace
        git -C $workspace remote add origin 'https://user:secret@github.com/example/project.git'
        $recordPath = Join-Path $workspace 'provider.json'
        @{
            number = 123
            baseRefOid = ('a' * 40)
            headRefOid = ('b' * 40)
            baseRefName = 'main'
            headRefName = 'feature/docs'
        } | ConvertTo-Json |
            Set-Content -LiteralPath $recordPath -Encoding utf8

        $output = & pwsh -NoProfile -File $script:Resolver `
            -Url 'https://github.com/example/project/pull/123' `
            -RepositoryPath $workspace `
            -ProviderRecordPath $recordPath
        $LASTEXITCODE | Should -Be 0
        $comparison = $output | ConvertFrom-Json
        $comparison.comparison | Should -BeExactly 'merge-base'
        $comparison.baseCommit | Should -BeExactly ('a' * 40)
        $comparison.headCommit | Should -BeExactly ('b' * 40)
        $comparison.remoteName | Should -BeExactly 'origin'
        $comparison.repositoryIdentity | Should -BeExactly 'github.com/example/project'
        $comparison.PSObject.Properties.Name | Should -Not -Contain 'remoteUrl'
        ($output -join [Environment]::NewLine) | Should -Not -Match 'user:secret'
    }
}
