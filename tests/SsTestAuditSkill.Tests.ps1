#Requires -Version 7.6

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $true

BeforeAll {
    . (Join-Path $PSScriptRoot 'lib\Resolve-CheckoutNativeExecutable.ps1')
    $script:Checkout = Split-Path -Parent $PSScriptRoot
    $script:Skill = Join-Path $script:Checkout 'skills\ss-test-audit'
    $script:TestAuditBinary = Resolve-CheckoutNativeExecutable -RepoRoot $script:Checkout
    . (Join-Path $script:Skill 'scripts\lib\PullRequestResolution.ps1')
}

Describe 'ss-test-audit skill contract' {
    It 'uses native assignment preparation and direct typed worker parsing' {
        $commands = Get-Content -LiteralPath (
            Join-Path $script:Skill 'commands.md'
        ) -Raw
        $skill = Get-Content -LiteralPath (
            Join-Path $script:Skill 'SKILL.md'
        ) -Raw
        $agent = Get-Content -LiteralPath (
            Join-Path $script:Checkout 'agents\ss-test-audit-worker.agent.md'
        ) -Raw
        $schema = Join-Path $script:Skill 'schemas\audit-assignment.schema.json'

        $commands | Should -Match 'test-audit prepare-assignment'
        $skill | Should -Match 'prepare-assignment'
        $agent | Should -Match 'parse the\s+assignment directly as the current version'
        Test-Path -LiteralPath $schema | Should -BeFalse
        $commands + $skill + $agent | Should -Not -Match 'audit-assignment\.schema\.json'
    }

    It 'preserves viewer clarification, navigation, and splitter behavior' {
        $node = Get-Command node -CommandType Application -ErrorAction SilentlyContinue | Select-Object -First 1
        if ($null -eq $node) {
            Set-ItResult -Skipped -Because 'Node.js is not available on PATH.'
            return
        }

        $output = & $node.Source (
            Join-Path $PSScriptRoot 'ss-test-audit\viewer-behavior.mjs'
        )
        $LASTEXITCODE | Should -Be 0
        $output | Should -Contain 'viewer behavior tests passed'
    }

    It 'maps GitHub and Azure DevOps records to provider-neutral source and target commits' {
        $githubUrl = 'https://github.com/example/project/pull/42'
        $githubCoordinates = Get-TestAuditPullRequestCoordinates -Url $githubUrl
        $github = Resolve-TestAuditProviderComparison -Coordinates $githubCoordinates -Record ([pscustomobject]@{
            baseRefOid = 'a' * 40
            headRefOid = 'b' * 40
            baseRefName = 'main'
            headRefName = 'feature'
            number = 42
        })
        $github.provider | Should -Be 'gitHub'
        $github.baseCommit | Should -Be ('a' * 40)
        $github.headCommit | Should -Be ('b' * 40)

        $adoUrl = 'https://dev.azure.com/example/Platform/_git/project/pullrequest/84'
        $adoCoordinates = Get-TestAuditPullRequestCoordinates -Url $adoUrl
        $ado = Resolve-TestAuditProviderComparison -Coordinates $adoCoordinates -Record ([pscustomobject]@{
            pullRequestId = 84
            sourceRefName = 'refs/heads/feature'
            targetRefName = 'refs/heads/main'
            repository = @{
                name = 'project'
                project = @{ name = 'Platform' }
            }
            lastMergeSourceCommit = @{ commitId = 'c' * 40 }
            lastMergeTargetCommit = @{ commitId = 'd' * 40 }
            lastMergeCommit = @{ commitId = 'e' * 40 }
        })
        $ado.provider | Should -Be 'azureDevOps'
        $ado.headCommit | Should -Be ('c' * 40)
        $ado.baseCommit | Should -Be ('d' * 40)
        $ado.headCommit | Should -Not -Be ('e' * 40)
        $wrongId = [pscustomobject]@{
            pullRequestId = 85
            sourceRefName = 'refs/heads/feature'
            targetRefName = 'refs/heads/main'
            repository = @{
                name = 'project'
                project = @{ name = 'Platform' }
            }
            lastMergeSourceCommit = @{ commitId = 'c' * 40 }
            lastMergeTargetCommit = @{ commitId = 'd' * 40 }
        }
        { Resolve-TestAuditProviderComparison -Coordinates $adoCoordinates -Record $wrongId } |
            Should -Throw
        $missingId = $wrongId.PSObject.Copy()
        $missingId.PSObject.Properties.Remove('pullRequestId')
        { Resolve-TestAuditProviderComparison -Coordinates $adoCoordinates -Record $missingId } |
            Should -Throw
        { Get-TestAuditPullRequestCoordinates `
            -Url 'https://untrusted.example/Platform/_git/project/pullrequest/84' } |
            Should -Throw

        Assert-TestAuditRepositoryIdentity -Coordinates $adoCoordinates -RemoteUrls @(
            'https://gitlab.example.invalid/example/Platform/project.git'
            'https://example@dev.azure.com/example/Platform/_git/project'
        )
        $spaced = Get-TestAuditPullRequestCoordinates `
            -Url 'https://dev.azure.com/example/My%20Project/_git/My%20Repo/pullrequest/7'
        Assert-TestAuditRepositoryIdentity -Coordinates $spaced -RemoteUrls @(
            'https://example.visualstudio.com/My%20Project/_git/My%20Repo'
        )
        { Assert-TestAuditRepositoryIdentity -Coordinates $adoCoordinates -RemoteUrls @(
            'https://dev.azure.com/example/Other/_git/project'
        ) } | Should -Throw
        { Assert-TestAuditRepositoryIdentity -Coordinates $adoCoordinates -RemoteUrls @() } |
            Should -Throw
        $shortcut = Get-Content -LiteralPath (
            Join-Path $script:Skill 'scripts\Resolve-PullRequest.ps1'
        ) -Raw
        $shortcut | Should -Not -Match 'baseRepository'
        $shortcut | Should -Not -Match '--project'
    }

    It 'runs the Azure DevOps shortcut from a captured record without service credentials' {
        $root = Join-Path ([IO.Path]::GetTempPath()) "test-audit-pr-$([guid]::NewGuid())"
        try {
            New-Item -ItemType Directory -Path $root | Out-Null
            git -C $root init --quiet
            git -C $root config user.name Fixture
            git -C $root config user.email fixture@example.invalid
            git -C $root remote add origin 'https://example@dev.azure.com/example/Platform/_git/project'
            git -C $root remote add unrelated 'https://gitlab.com/example/project.git'
            'base' | Set-Content -LiteralPath (Join-Path $root 'source.txt')
            git -C $root add source.txt
            git -C $root commit --quiet -m base
            $target = (git -C $root rev-parse HEAD).Trim()
            'source' | Set-Content -LiteralPath (Join-Path $root 'source.txt')
            git -C $root add source.txt
            git -C $root commit --quiet -m source
            $source = (git -C $root rev-parse HEAD).Trim()
            $recordPath = Join-Path $root 'pr.json'
            @{
                pullRequestId = 84
                sourceRefName = 'refs/heads/feature'
                targetRefName = 'refs/heads/main'
                repository = @{ name = 'project'; project = @{ name = 'Platform' } }
                lastMergeSourceCommit = @{ commitId = $source }
                lastMergeTargetCommit = @{ commitId = $target }
                lastMergeCommit = @{ commitId = 'e' * 40 }
            } | ConvertTo-Json -Depth 10 | Set-Content -LiteralPath $recordPath

            $resolved = & (Join-Path $script:Skill 'scripts\Resolve-PullRequest.ps1') `
                -Url 'https://dev.azure.com/example/Platform/_git/project/pullrequest/84' `
                -RepositoryPath $root `
                -ProviderRecordPath $recordPath |
                ConvertFrom-Json
            $resolved.provider | Should -Be 'azureDevOps'
            $resolved.baseCommit | Should -Be $target
            $resolved.headCommit | Should -Be $source
            $resolved.comparison | Should -Be 'merge-base'
            $resolved.remoteName | Should -Be 'origin'
        } finally {
            Remove-Item -LiteralPath $root -Recurse -Force -ErrorAction SilentlyContinue
        }
    }

}
