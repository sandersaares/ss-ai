#Requires -Version 7.6

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $true

BeforeAll {
    . (Join-Path $PSScriptRoot 'lib\Resolve-CheckoutNativeExecutable.ps1')
    $script:Checkout = Split-Path -Parent $PSScriptRoot
    $script:Skill = Join-Path $script:Checkout 'skills\ss-test-audit'
    $script:WorkflowFixture = Join-Path $script:Checkout 'evals\ss-test-audit\fixtures\workflow'
    $script:WorkflowGrader = Join-Path $script:Checkout 'dev\ss-test-audit\evals\Test-TestAuditWorkflow.ps1'
    $script:TestAuditBinary = Resolve-CheckoutNativeExecutable -RepoRoot $script:Checkout
    . (Join-Path $script:Skill 'scripts\lib\PullRequestResolution.ps1')

    # Validate submitted data with the same schema a caller consumes.

    # Produces the smallest complete workflow result accepted by the semantic grader.
    function New-TestAuditWorkflowWorkspace {
        [CmdletBinding(PositionalBinding = $false)]
        param()

        $workspace = Join-Path $TestDrive ([guid]::NewGuid().ToString('N'))
        Copy-Item -LiteralPath $script:WorkflowFixture -Destination $workspace -Recurse
        $batch = Get-Content -LiteralPath (
            Join-Path $workspace 'semantic\semantic-batch.json'
        ) -Raw | ConvertFrom-Json
        $search = Get-Content -LiteralPath (
            Join-Path $workspace 'semantic\semantic-search-results.json'
        ) -Raw | ConvertFrom-Json
        $roundTripHandle = @(
            $search.results.matches | Where-Object {
                $_.path -eq 'docs/serialization.md'
            }
        )[0].evidenceHandle
        $spellingHandle = @(
            $search.results.matches | Where-Object {
                $_.path -eq 'docs/representation.md'
            }
        )[0].evidenceHandle
        $perspectives = @(
            $batch.assertions | ForEach-Object {
                $hint = @($_.testPerspectiveHints)[0]
                @{
                    testId = $hint.testId
                    subjectScopeId = $hint.subjectScopeId
                    perspective = $hint.perspective
                }
            }
        )
        $documented = @{
            classification = 'Documented'
            observedFact = 'The ordered values survive emit and parse.'
            rationale = 'The public serialization contract states this round trip.'
            citationHandles = @($roundTripHandle)
            decisiveClause = 'emit followed by parse preserves the ordered set of input values.'
            observationStrength = 'exact'
        }
        $incidental = @{
            classification = 'Incidental'
            observedFact = 'The emitted spelling is the asserted spelling.'
            rationale = 'The contract permits another parseable spelling.'
            citationHandles = @($spellingHandle)
            incidentalReason = 'The exact spelling is one permitted representation.'
            inspectedAuthorityRuleIds = @('publicRuntimeDocs')
            missingPremise = 'No public clause requires this exact spelling.'
            observationStrength = 'exact'
        }
        $submission = @{
            rows = @(
                @{
                    assertionId = $batch.assertions[0].id
                    actualOutcome = 'The ordered values round trip.'
                    judgmentBasis = 'predicateEvidence'; labels = @($documented)
                    testPerspectives = @($perspectives[0])
                }
                @{
                    assertionId = $batch.assertions[1].id
                    actualOutcome = 'The exact spelling is observed.'
                    judgmentBasis = 'predicateEvidence'; labels = @($incidental)
                    testPerspectives = @($perspectives[1])
                }
                @{
                    assertionId = $batch.assertions[2].id
                    actualOutcome = 'Both the round trip and spelling are observed.'
                    judgmentBasis = 'predicateEvidence'
                    labels = @($documented, $incidental)
                    testPerspectives = @($perspectives[2])
                }
            )
        }
        $submissionPath = Join-Path $workspace 'submission.json'
        $submission | ConvertTo-Json -Depth 30 | Set-Content -LiteralPath $submissionPath
        & $script:TestAuditBinary test-audit submit `
            --state-directory (Join-Path $workspace 'semantic\state') `
            --batch-path (Join-Path $workspace 'semantic\semantic-batch.json') `
            --submission-path $submissionPath `
            --output-path (Join-Path $workspace 'semantic\next-batch.json') `
            --count 25 |
            Set-Content -LiteralPath (Join-Path $workspace 'submit-receipt.json')
        & $script:TestAuditBinary test-audit report `
            --state-directory (Join-Path $workspace 'semantic\state') |
            Set-Content -LiteralPath (Join-Path $workspace 'report-receipt.json')

        $report = Get-Content -LiteralPath (Join-Path $workspace 'report-receipt.json') -Raw |
            ConvertFrom-Json -AsHashtable
        $summary = Get-Content -LiteralPath ([string] $report.summaryJsonPath) -Raw |
            ConvertFrom-Json -AsHashtable
        $final = [ordered]@{}
        foreach ($field in @(
            'auditId', 'testCount', 'assertionCount', 'classificationCounts',
            'testPerspectiveCounts', 'noCountedAssertionCount',
            'incidentalOnlyCount', 'unlinkedAssertionCount',
            'fallibleValueCheckCount', 'clarificationRequestCount',
            'clarificationGroupCount', 'undecidableReviewCount',
            'conditionalAssertionCount', 'diagnosticCount'
        )) {
            $final[$field] = $report[$field]
        }
        $final.modules = $summary.modules
        $final.artifactPaths = [ordered]@{}
        foreach ($field in @(
            'summaryJsonPath', 'summaryPath', 'detailsJsonPath', 'detailsPath', 'viewerPath'
        )) {
            $final.artifactPaths[$field] = $report[$field]
        }
        $final | ConvertTo-Json -Depth 30 |
            Set-Content -LiteralPath (Join-Path $workspace 'final-summary.json')
        return $workspace
    }

    function Invoke-TestAuditWorkflowGrader {
        [CmdletBinding(PositionalBinding = $false)]
        param(
            [Parameter(Mandatory)]
            [string] $Workspace
        )

        $start = [Diagnostics.ProcessStartInfo]::new((Get-Process -Id $PID).Path)
        $start.UseShellExecute = $false
        $start.RedirectStandardOutput = $true
        $start.RedirectStandardError = $true
        $start.Environment['WAZA_WORKSPACE_DIR'] = $Workspace
        foreach ($argument in @(
            '-NoProfile', '-NonInteractive', '-File', $script:WorkflowGrader,
            '-Scenario', 'semantic-evidence-boundaries',
            '-FixtureSourcePath', $script:WorkflowFixture,
            '-SchemaSourcePath', (Join-Path $script:Skill 'schemas')
        )) {
            $start.ArgumentList.Add($argument)
        }
        $process = [Diagnostics.Process]::Start($start)
        try {
            $output = $process.StandardOutput.ReadToEndAsync()
            $errorOutput = $process.StandardError.ReadToEndAsync()
            $process.WaitForExit()
            return @{
                ExitCode = $process.ExitCode
                Output = $output.GetAwaiter().GetResult() +
                    $errorOutput.GetAwaiter().GetResult()
            }
        } finally {
            $process.Dispose()
        }
    }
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

    It 'rejects a non-object final summary' -ForEach @(
        @{ Name = 'null'; Json = 'null' }
        @{ Name = 'empty array'; Json = '[]' }
        @{ Name = 'singleton array'; Json = '[{"summary":"value"}]' }
        @{ Name = 'primitive'; Json = '"summary"' }
    ) {
        $workspace = New-TestAuditWorkflowWorkspace
        $valid = Invoke-TestAuditWorkflowGrader -Workspace $workspace
        $valid.ExitCode | Should -Be 0 -Because $valid.Output
        $Json | Set-Content -LiteralPath (
            Join-Path $workspace 'final-summary.json'
        ) -NoNewline

        $invalid = Invoke-TestAuditWorkflowGrader -Workspace $workspace

        $invalid.ExitCode | Should -Not -Be 0
        $invalid.Output | Should -Match 'non-null JSON object'
    }

    It 'rejects malformed persisted classification journals' -ForEach @(
        @{ Name = 'null'; Json = 'null'; Message = 'non-null JSON object' }
        @{ Name = 'missing classifications'; Json = '{}'; Message = 'classifications must be an array' }
        @{ Name = 'null classifications'; Json = '{"classifications":null}'; Message = 'classifications must be an array' }
        @{ Name = 'object classifications'; Json = '{"classifications":{}}'; Message = 'classifications must be an array' }
        @{ Name = 'null entry'; Json = '{"classifications":[null]}'; Message = 'classification 0 must be a non-null JSON object' }
        @{ Name = 'array entry'; Json = '{"classifications":[[]]}'; Message = 'classification 0 must be a non-null JSON object' }
        @{ Name = 'primitive entry'; Json = '{"classifications":[1]}'; Message = 'classification 0 must be a non-null JSON object' }
    ) {
        $workspace = New-TestAuditWorkflowWorkspace
        $Json | Set-Content -LiteralPath (
            Join-Path $workspace 'semantic\state\classifications.json'
        ) -NoNewline

        $invalid = Invoke-TestAuditWorkflowGrader -Workspace $workspace

        $invalid.ExitCode | Should -Not -Be 0
        $invalid.Output | Should -Match $Message
    }

    It 'rejects scalar citation handles' {
        $workspace = New-TestAuditWorkflowWorkspace
        $submissionPath = Join-Path $workspace 'submission.json'
        $submission = Get-Content -LiteralPath $submissionPath -Raw |
            ConvertFrom-Json -AsHashtable
        $submission.rows[0].labels[0].citationHandles =
            $submission.rows[0].labels[0].citationHandles[0]
        $submission | ConvertTo-Json -Depth 30 | Set-Content -LiteralPath $submissionPath

        $invalid = Invoke-TestAuditWorkflowGrader -Workspace $workspace

        $invalid.ExitCode | Should -Not -Be 0
        $invalid.Output | Should -Match 'citationHandles must be an array'
    }

    It 'rejects citation handle casing changes' {
        $workspace = New-TestAuditWorkflowWorkspace
        $submissionPath = Join-Path $workspace 'submission.json'
        $submission = Get-Content -LiteralPath $submissionPath -Raw |
            ConvertFrom-Json -AsHashtable
        $handle = [string] $submission.rows[0].labels[0].citationHandles[0]
        $submission.rows[0].labels[0].citationHandles =
            @($handle.ToUpperInvariant())
        $submission | ConvertTo-Json -Depth 30 | Set-Content -LiteralPath $submissionPath

        $invalid = Invoke-TestAuditWorkflowGrader -Workspace $workspace

        $invalid.ExitCode | Should -Not -Be 0
        $invalid.Output | Should -Match 'unknown evidence handle'
    }

    It 'rejects duplicate final module names' {
        $workspace = New-TestAuditWorkflowWorkspace
        $finalPath = Join-Path $workspace 'final-summary.json'
        $final = Get-Content -LiteralPath $finalPath -Raw |
            ConvertFrom-Json -AsHashtable
        $final.modules = @($final.modules[0], $final.modules[0])
        $final | ConvertTo-Json -Depth 30 | Set-Content -LiteralPath $finalPath

        $invalid = Invoke-TestAuditWorkflowGrader -Workspace $workspace

        $invalid.ExitCode | Should -Not -Be 0
        $invalid.Output | Should -Match 'duplicate module names'
    }

    It 'rejects final summary perspective count mismatches' {
        $workspace = New-TestAuditWorkflowWorkspace
        $finalPath = Join-Path $workspace 'final-summary.json'
        $final = Get-Content -LiteralPath $finalPath -Raw |
            ConvertFrom-Json -AsHashtable
        $final.testPerspectiveCounts.external++
        $final | ConvertTo-Json -Depth 30 | Set-Content -LiteralPath $finalPath

        $invalid = Invoke-TestAuditWorkflowGrader -Workspace $workspace

        $invalid.ExitCode | Should -Not -Be 0
        $invalid.Output | Should -Match "test perspective count 'external' differs"
    }

    It 'rejects module rate tampering in both native summary and final summary' {
        $workspace = New-TestAuditWorkflowWorkspace
        $report = Get-Content -LiteralPath (
            Join-Path $workspace 'report-receipt.json'
        ) -Raw | ConvertFrom-Json -AsHashtable
        $summaryPath = [string] $report.summaryJsonPath
        $summary = Get-Content -LiteralPath $summaryPath -Raw |
            ConvertFrom-Json -AsHashtable
        $summary.modules[0].noExplicitlyDocumentedPromiseRate += 0.5
        $summary | ConvertTo-Json -Depth 30 | Set-Content -LiteralPath $summaryPath
        $finalPath = Join-Path $workspace 'final-summary.json'
        $final = Get-Content -LiteralPath $finalPath -Raw |
            ConvertFrom-Json -AsHashtable
        $final.modules = $summary.modules
        $final | ConvertTo-Json -Depth 30 | Set-Content -LiteralPath $finalPath

        $generationDirectory = Split-Path -Parent $summaryPath
        $manifestPath = Join-Path $generationDirectory 'manifest.json'
        $manifest = Get-Content -LiteralPath $manifestPath -Raw |
            ConvertFrom-Json -AsHashtable
        $manifest.artifacts.'summary.json' = [Convert]::ToHexString(
            [Security.Cryptography.SHA256]::HashData(
                [IO.File]::ReadAllBytes($summaryPath)
            )
        )
        $manifest | ConvertTo-Json -Depth 30 | Set-Content -LiteralPath $manifestPath
        $latestPath = Join-Path (Split-Path -Parent $generationDirectory) 'latest.json'
        $latest = Get-Content -LiteralPath $latestPath -Raw |
            ConvertFrom-Json -AsHashtable
        $latest.manifestSha256 = [Convert]::ToHexString(
            [Security.Cryptography.SHA256]::HashData(
                [IO.File]::ReadAllBytes($manifestPath)
            )
        )
        $latest | ConvertTo-Json -Depth 30 | Set-Content -LiteralPath $latestPath

        $invalid = Invoke-TestAuditWorkflowGrader -Workspace $workspace

        $invalid.ExitCode | Should -Not -Be 0
        $invalid.Output | Should -Match 'differs from persisted native classifications'
    }

    It 'rejects boolean final perspective counts' {
        $workspace = New-TestAuditWorkflowWorkspace
        $finalPath = Join-Path $workspace 'final-summary.json'
        $final = Get-Content -LiteralPath $finalPath -Raw |
            ConvertFrom-Json -AsHashtable
        $final.testPerspectiveCounts.unresolved = $false
        $final | ConvertTo-Json -Depth 30 | Set-Content -LiteralPath $finalPath

        $invalid = Invoke-TestAuditWorkflowGrader -Workspace $workspace

        $invalid.ExitCode | Should -Not -Be 0
        $invalid.Output | Should -Match "test perspective count 'unresolved' must be an integer"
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
