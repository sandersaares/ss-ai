#Requires -Version 7.6

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $true

BeforeAll {
    $script:Checkout = Split-Path -Parent $PSScriptRoot
    $script:Skill = Join-Path $script:Checkout 'skills\ss-test-audit'
    $script:WorkflowFixture = Join-Path $script:Checkout 'evals\ss-test-audit\fixtures\workflow'
    $script:WorkflowGrader = Join-Path $script:Checkout 'dev\ss-test-audit\evals\Test-TestAuditWorkflow.ps1'
    . (Join-Path $script:Skill 'scripts\lib\PullRequestResolution.ps1')

    # Validate submitted data with the same schema a caller consumes.
    function Test-AuditRecord {
        param([string] $Schema, [hashtable] $Record)
        $json = ConvertTo-Json -InputObject $Record -Depth 20
        Test-Json -Json $json -SchemaFile (Join-Path $script:Skill "schemas\$Schema.schema.json") -ErrorAction SilentlyContinue
    }

    # Produces the smallest complete workflow result accepted by the semantic grader.
    function New-TestAuditWorkflowWorkspace {
        [CmdletBinding(PositionalBinding = $false)]
        param()

        $workspace = Join-Path $TestDrive ([guid]::NewGuid().ToString('N'))
        Copy-Item -LiteralPath $script:WorkflowFixture -Destination $workspace -Recurse
        $perspectives = @(
            @{ testId = 'T000001'; subjectScopeId = 'library'; perspective = 'external' },
            @{ testId = 'T000002'; subjectScopeId = 'library'; perspective = 'external' },
            @{ testId = 'T000003'; subjectScopeId = 'library'; perspective = 'external' }
        )
        $documented = @{
            classification = 'Documented'
            evidenceStatus = 'Confirmed'
            observedFact = 'The ordered values survive emit and parse.'
            rationale = 'The public serialization contract states this round trip.'
            citationHandles = @('E0123456789ab-1')
            decisiveClause = 'emit followed by parse preserves the ordered set of input values.'
            observationStrength = 'exact'
        }
        $incidental = @{
            classification = 'Incidental'
            evidenceStatus = 'Confirmed'
            observedFact = 'The emitted spelling is the asserted spelling.'
            rationale = 'The contract permits another parseable spelling.'
            citationHandles = @('E0123456789ab-2')
            incidentalReason = 'The exact spelling is one permitted representation.'
            inspectedAuthorityRuleIds = @('publicRuntimeDocs')
            missingPremise = 'No public clause requires this exact spelling.'
            observationStrength = 'exact'
        }
        $submission = @{
            schemaVersion = 4
            batchFingerprint = '1' * 64
            rows = @(
                @{
                    assertionId = 'A000001'; actualOutcome = 'The ordered values round trip.'
                    judgmentBasis = 'predicateEvidence'; labels = @($documented)
                    testPerspectives = @($perspectives[0])
                }
                @{
                    assertionId = 'A000002'; actualOutcome = 'The exact spelling is observed.'
                    judgmentBasis = 'predicateEvidence'; labels = @($incidental)
                    testPerspectives = @($perspectives[1])
                }
                @{
                    assertionId = 'A000003'
                    actualOutcome = 'Both the round trip and spelling are observed.'
                    judgmentBasis = 'predicateEvidence'
                    labels = @($documented, $incidental)
                    testPerspectives = @($perspectives[2])
                }
            )
        }
        $submissionPath = Join-Path $workspace 'submission.json'
        $submission | ConvertTo-Json -Depth 30 | Set-Content -LiteralPath $submissionPath
        $stub = Join-Path $workspace 'Invoke-TestAuditStub.ps1'
        & $stub -Scenario semantic -Subcommand submit -SubmissionPath $submissionPath |
            Out-Null
        & $stub -Scenario semantic -Subcommand report | Out-Null

        $report = Get-Content -LiteralPath (Join-Path $workspace 'report-receipt.json') -Raw |
            ConvertFrom-Json -AsHashtable
        $summary = Get-Content -LiteralPath (Join-Path $workspace 'summary.json') -Raw |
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
    It 'validates version 1 worker assignments and their identity, fingerprint, and authority' {
        $assignment = @{
            schemaVersion = 1
            stateDir = 'C:\session\audit-state'
            auditId = 'a' * 24
            batchPath = 'C:\session\audit-state\batch-0001.json'
            batchFingerprint = 'b' * 64
            displayPath = 'C:\session\audit-state\batch-0001.md'
            contractProfilePath = 'C:\session\audit-state\contract-profile.json'
            submissionOutputPath = 'C:\session\audit-state\submission-0001.json'
            skillRoot = 'C:\skills\ss-test-audit'
            executable = 'C:\tools\ss-ai.exe'
            authority = 'semanticClassification'
        }

        Test-AuditRecord -Schema 'audit-assignment' -Record $assignment |
            Should -BeTrue

        $assignmentBytes = [Text.Encoding]::UTF8.GetBytes(
            (ConvertTo-Json -InputObject $assignment -Depth 20)
        )
        $assignmentSha256 = [Convert]::ToHexString(
            [Security.Cryptography.SHA256]::HashData($assignmentBytes)
        ).ToLowerInvariant()
        $swapped = $assignment.Clone()
        $swapped.authority = 'evidenceOnly'
        Test-AuditRecord -Schema 'audit-assignment' -Record $swapped |
            Should -BeTrue
        $swappedBytes = [Text.Encoding]::UTF8.GetBytes(
            (ConvertTo-Json -InputObject $swapped -Depth 20)
        )
        $swappedSha256 = [Convert]::ToHexString(
            [Security.Cryptography.SHA256]::HashData($swappedBytes)
        ).ToLowerInvariant()
        $swappedSha256 | Should -Not -Be $assignmentSha256

        foreach ($field in @('auditId', 'batchFingerprint', 'authority')) {
            $missing = $assignment.Clone()
            $missing.Remove($field)
            Test-AuditRecord -Schema 'audit-assignment' -Record $missing |
                Should -BeFalse
        }

        foreach ($invalid in @(
            @{ Field = 'auditId'; Value = 'not-an-audit-id' },
            @{ Field = 'batchFingerprint'; Value = 'short' },
            @{ Field = 'authority'; Value = 'unbounded' }
        )) {
            $record = $assignment.Clone()
            $record[$invalid.Field] = $invalid.Value
            Test-AuditRecord -Schema 'audit-assignment' -Record $record |
                Should -BeFalse
        }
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

    It 'ships parseable native recipes and resolves their local file references' {
        $commands = Get-Content -LiteralPath (Join-Path $script:Skill 'commands.md') -Raw
        $nativeCommands = foreach ($block in [regex]::Matches($commands, '(?ms)^```powershell\r?\n(.*?)^```')) {
            $tokens = $null
            $errors = $null
            $ast = [System.Management.Automation.Language.Parser]::ParseInput(
                $block.Groups[1].Value, [ref]$tokens, [ref]$errors
            )
            $errors | Should -BeNullOrEmpty
            foreach ($command in $ast.FindAll({
                param($node)
                $node -is [System.Management.Automation.Language.CommandAst] -and
                    $node.GetCommandName() -eq 'ss-ai'
            }, $true)) {
                $command.CommandElements[1].Value | Should -BeIn @('test-audit', 'workflow')
                if ($command.CommandElements[1].Value -eq 'test-audit') {
                    $command.CommandElements[2].Value
                }
            }
        }
        $requiredCommands = @(
            'initialize', 'search', 'context', 'evidence', 'review-candidates', 'reinitialize', 'next-batch', 'record-batch', 'advance',
            'submit', 'compare', 'report', 'render-viewer'
        )
        foreach ($command in $requiredCommands) {
            @($nativeCommands) | Should -Contain $command
        }
        foreach ($name in @(
            'SKILL.md',
            'commands.md',
            'evidence-and-classification.md',
            'discovery-reconciliation.md'
        )) {
            $document = Get-Content -LiteralPath (Join-Path $script:Skill $name) -Raw
            foreach ($link in [regex]::Matches($document, '\]\(([^/#:)][^#):]*)(?:#[^)]*)?\)')) {
                Test-Path -LiteralPath (Join-Path $script:Skill $link.Groups[1].Value) -PathType Leaf |
                    Should -BeTrue -Because "$name links to $($link.Groups[1].Value)"
            }
        }
    }

    It 'validates explicit and reuse submissions without allowing incomplete reuse' {
        $record = @{
            schemaVersion = 4; batchFingerprint = 'a' * 64
            rows = @(
                @{
                    assertionId = 'A000001'; actualOutcome = 'The returned value is nonempty.'
                    judgmentBasis = 'predicateEvidence'
                    labels = @(@{
                        classification = 'Implicit'; evidenceStatus = 'Ambiguous'
                        observedFact = 'The returned value is nonempty.'
                        rationale = 'The method name suggests presence.'
                        citationHandles = @(); observationStrength = 'exact'
                        inspectedAuthorityRuleIds = @('publicDesign')
                        missingPremise = 'No public clause promises nonempty values.'
                    })
                    reviewReason = 'Documentation clarification: Should this value be part of the public contract?'
                    callingTestIds = @()
                    testPerspectives = @()
                }
                @{
                    assertionId = 'A000002'; reuseFrom = 'A000001'; equivalenceConfirmed = $true
                    judgmentBasis = 'predicateEvidence'
                    labels = @(@{
                        classification = 'Implicit'; observedFact = 'The returned value is nonempty.'
                        citationHandles = @('E0123456789ab-2')
                        citationDecisiveClauses = @('Nonempty values are required.')
                    })
                    callingTestIds = @('T000002')
                    testPerspectives = @(@{
                        testId = 'T000002'; subjectScopeId = 'repository'; perspective = 'external'
                    })
                }
            )
        }
        Test-AuditRecord -Schema 'compact-submission' -Record $record | Should -BeTrue
        $record.rows[0].clarificationGroup = @{
            id = 'invalid-manifest'; question = 'Should invalid manifests fail?'
            rationale = 'One governing behavior for invalid package configuration.'
        }
        Test-AuditRecord -Schema 'compact-submission' -Record $record | Should -BeTrue
        # Implicit rows must carry an open clarification reviewReason; missing, alignment-only,
        # or unstructured reasons fail.
        $savedReviewReason = $record.rows[0].reviewReason
        $record.rows[0].Remove('reviewReason')
        Test-AuditRecord -Schema 'compact-submission' -Record $record | Should -BeFalse
        $record.rows[0].reviewReason = 'Needs manual check.'
        Test-AuditRecord -Schema 'compact-submission' -Record $record | Should -BeFalse
        $record.rows[0].reviewReason = 'Documentation alignment: Align wording only.'
        Test-AuditRecord -Schema 'compact-submission' -Record $record | Should -BeFalse
        $record.rows[0].reviewReason = $savedReviewReason
        $record.rows[0].labels[0].Remove('observationStrength')
        Test-AuditRecord -Schema 'compact-submission' -Record $record | Should -BeFalse
        $record.rows[0].labels[0].observationStrength = $null
        Test-AuditRecord -Schema 'compact-submission' -Record $record | Should -BeFalse
        $record.rows[0].labels[0].observationStrength = 'exact'
        $record.rows[0].labels[0].classification = 'Mixed'
        Test-AuditRecord -Schema 'compact-submission' -Record $record | Should -BeFalse
        $record.rows[0].labels[0].classification = 'Implicit'
        # Implicit reuse rows may omit reviewReason to inherit from reuseFrom,
        # but a supplied reviewReason must still use an open clarification prefix.
        $record.rows[1].reviewReason = 'Documentation alignment: Align wording only.'
        Test-AuditRecord -Schema 'compact-submission' -Record $record | Should -BeFalse
        $record.rows[1].reviewReason = 'Documentation clarification: Confirm inherited public clause.'
        Test-AuditRecord -Schema 'compact-submission' -Record $record | Should -BeTrue
        $record.rows[1].Remove('reviewReason')
        $record.rows[1].Remove('callingTestIds')
        Test-AuditRecord -Schema 'compact-submission' -Record $record | Should -BeTrue
    }

    It 'validates canonical judgments and rejects extra caller data' {
        # Each negative case starts from the known-valid category baseline so
        # only the named schema constraint differs.
        $newRow = {
            @{
                assertionId = 'A000001'; actualOutcome = 'The method returns an empty collection.'
                judgmentBasis = 'predicateEvidence'
                labels = @(@{
                    classification = 'Documented'; evidenceStatus = 'Confirmed'
                    observedFact = 'The method returns an empty collection.'
                    rationale = 'The API documents the empty case.'
                    citations = @(@{
                        path = 'README.md'; line = 1; endLine = 1; owner = '# API'
                        sourceRole = 'markdownDocumentation'; excerpt = 'Returns an empty collection.'
                    })
                    incidentalReason = $null; decisiveClause = 'Returns an empty collection.'
                    citationDecisiveClauses = @()
                    observationStrength = 'exact'; passingCounterexample = $null
                    inspectedAuthorityRuleIds = @(); missingPremise = $null
                    claimScope = 'runtimeBehavior'
                })
                callingTestIds = @('T000001')
                testPerspectives = @(@{
                    testId = 'T000001'; subjectScopeId = 'repository'; perspective = 'external'
                })
            }
        }
        $record = @{
            schemaVersion = 4; auditId = 'audit'; snapshotSha256 = 'a' * 64
            assertions = @(& $newRow)
        }
        Test-AuditRecord -Schema 'classification-batch' -Record $record | Should -BeTrue
        foreach ($row in @(
            {
                $row = & $newRow
                $row.labels[0].Remove('observationStrength')
                $row
            },
            {
                $row = & $newRow
                $row.labels[0].observationStrength = $null
                $row
            },
            {
                $row = & $newRow
                $row.labels[0].decisiveClause = $null
                $row
            },
            {
                $row = & $newRow
                $row.labels[0].observationStrength = 'substring'
                $row.labels[0].passingCounterexample = $null
                $row
            },
            {
                $row = & $newRow
                $row.labels[0].classification = 'Incidental'
                $row.labels[0].incidentalReason = $null
                $row
            },
            {
                $row = & $newRow
                $row.labels[0].classification = 'Implicit'
                $row.labels[0].evidenceStatus = 'Ambiguous'
                $row.labels[0].citations = @()
                $row.labels[0].decisiveClause = $null
                $row.labels[0].inspectedAuthorityRuleIds = @('publicDesign')
                $row.labels[0].missingPremise = 'No public clause promises the empty case.'
                $row
            },
            {
                $row = & $newRow
                $row.reviewReason = 'Unstructured review note.'
                $row
            },
            {
                $row = & $newRow
                $row.unexpected = 'extra field'
                $row
            }
        )) {
            $negative = @{
                schemaVersion = 4; auditId = 'audit'; snapshotSha256 = 'a' * 64
                assertions = @(& $row)
            }
            Test-AuditRecord -Schema 'classification-batch' -Record $negative | Should -BeFalse
        }
    }

    It 'validates exact revision-bound inventory corrections' {
        $record = @{
            schemaVersion = 1; repositoryRevision = 'a' * 40
            corrections = @(
                @{
                    path = 'tests/check.rs'; line = 4; endLine = 4
                    expression = 'holder.as_mut().expect("fixture still present")'
                    candidateRole = 'fixtureSetup'; candidateDisposition = 'excluded'
                    reason = 'The option holds callback-local test state rather than an audited API result.'
                }
            )
        }
        Test-AuditRecord -Schema 'inventory-corrections' -Record $record | Should -BeTrue
        $record.corrections[0].Remove('reason')
        Test-AuditRecord -Schema 'inventory-corrections' -Record $record | Should -BeFalse
    }

    It 'validates an explicit contract-authority profile' {
        $record = @{
            schemaVersion = 3; name = 'CLI'; interface = 'command line'; audience = 'CLI users'
            entryPoints = @('dure'); internalSurfaces = @('src/')
            subjectScopes = @(@{ id = 'repository'; pathPrefix = '.' })
            authorities = @(@{
                id = 'publicDesign'; pathPrefix = 'docs/design.md'
                interface = 'command line'; purpose = 'behavioralDesign'
                documentationScope = 'external'; subjectScopeIds = @('repository')
                sourceRoles = @('markdownDocumentation'); admissible = $true
                authority = 'Public command behavior'; scope = 'CLI output'
            })
            unresolved = @()
        }
        Test-AuditRecord -Schema 'contract-profile' -Record $record | Should -BeTrue
        $record.entryPoints = @()
        Test-AuditRecord -Schema 'contract-profile' -Record $record | Should -BeFalse
        $record.entryPoints = @('dure')
        $record.authorities[0].sourceRoles = @('publicApiDocumentation')
        Test-AuditRecord -Schema 'contract-profile' -Record $record | Should -BeFalse
    }

    It 'validates journal-bound semantic review evidence' {
        $record = @{
            schemaVersion = 1; auditId = 'audit'
            snapshotSha256 = 'a' * 64
            journalSha256 = 'b' * 64
            reviews = @(@{
                assertionId = 'A000001'
                counterexample = 'A contract-conforming alternative uses a different private representation.'
                disposition = 'retained'
            })
        }
        Test-AuditRecord -Schema 'semantic-review' -Record $record | Should -BeTrue
        $record.Remove('journalSha256')
        Test-AuditRecord -Schema 'semantic-review' -Record $record | Should -BeFalse
    }

    It 'validates candidate review records' {
        $record = @{
            schemaVersion = 2; auditId = 'audit'; snapshotSha256 = 'a' * 64
            repositoryRevision = 'revision'; candidateCount = 30
            offset = 0; pageCount = 1; remaining = 29; nextOffset = 1
            nextAction = 'review-candidates'; finalResponseAllowed = $false
            directive = 'Review this page and continue with --offset 1.'
            candidates = @(@{
                assertionId = 'A000001'; path = 'src/lib.rs'; line = 4; endLine = 4
                expression = 'assert!(false)'; fileSha256 = 'b' * 64
                scannerKind = 'assertion'; testTraitCallback = $true
                suggestedDisposition = @{
                    candidateRole = 'faultInjection'; candidateDisposition = 'excluded'
                    reason = 'The callback injects a consumed failure.'
                }
            })
        }
        Test-AuditRecord -Schema 'candidate-review' -Record $record | Should -BeTrue
        $finalRecord = $record.Clone()
        $finalRecord.offset = 29
        $finalRecord.remaining = 0
        $finalRecord.nextOffset = $null
        $finalRecord.nextAction = 'next-batch'
        Test-AuditRecord -Schema 'candidate-review' -Record $finalRecord | Should -BeTrue
        $contradictoryMore = $record.Clone()
        $contradictoryMore.remaining = 1
        $contradictoryMore.nextOffset = $null
        $contradictoryMore.nextAction = 'next-batch'
        Test-AuditRecord -Schema 'candidate-review' -Record $contradictoryMore | Should -BeFalse
        $contradictoryDone = $finalRecord.Clone()
        $contradictoryDone.nextOffset = 30
        $contradictoryDone.nextAction = 'review-candidates'
        Test-AuditRecord -Schema 'candidate-review' -Record $contradictoryDone | Should -BeFalse
        $record.candidates[0].suggestedDisposition.candidateDisposition = 'included'
        Test-AuditRecord -Schema 'candidate-review' -Record $record | Should -BeFalse
    }

    It 'validates the completed summary and details as distinct records' {
        $identity = @{
            schemaVersion = 10; auditId = 'audit'; snapshotSha256 = 'a' * 64
            contentSha256 = 'b' * 64; indexSha256 = 'c' * 64
            toolVersion = '0.1.0'; rubricVersion = '5'
            contractProfileSha256 = 'e' * 64
            judgmentJournalSha256 = 'f' * 64
            repositoryRevision = 'unversioned'; repositoryRoot = 'repository'; scopePaths = @()
            selection = $null
        }
        $summary = $identity + @{
            status = 'complete'; nextAction = 'complete'; finalResponseAllowed = $true
            semanticReviewRequired = $false
            indexedFileCount = 0; sourceLanguages = @{}; testCount = 0; assertionCount = 0
            moduleCount = 1; classificationCounts = @{}
            modules = @(@{
                module = 'src'
                assertionCount = 1
                noExplicitlyDocumentedPromiseCount = 0
                noApplicableContractCheckCount = 0
                noExplicitlyDocumentedPromiseRate = 0
                noApplicableContractCheckRate = 0
            })
            testPerspectiveCounts = @{ internal = 1; external = 0; unresolved = 0 }
            diagnosticCount = 0
            noCountedAssertionCount = 0; incidentalOnlyCount = 0; unlinkedAssertionCount = 0
            fallibleValueCheckCount = 0; conditionalAssertionCount = 0
            correctionCount = 0
            consistencyDiagnosticCount = 0
            counterexampleReviewCount = 0
            clarificationRequestCount = 0
            clarificationGroupCount = 0
            undecidableReviewCount = 0
        }
        $details = $identity + @{
            assertionTrace = @(@{
                assertion = @{
                    id = 'A000001'; kind = 'assertion'; language = 'rust'; path = 'src/lib.rs'
                    line = 4; endLine = 4; column = 5; expression = 'assert!(ready())'
                    fileSha256 = 'd' * 64; ownerLine = 3; ownerEndLine = 5
                    containingTestId = 'T000001'; helperName = $null; callingTestIds = @()
                    testTraitCallback = $false
                    callerEvidence = @(); unresolvedCallerCandidates = @()
                }
                classification = @{
                    assertionId = 'A000001'; actualOutcome = 'The API reports ready.'
                    judgmentBasis = 'predicateEvidence'
                    labels = @(@{
                        classification = 'Documented'; evidenceStatus = 'Confirmed'
                        observedFact = 'The API reports readiness.'
                        rationale = 'Public documentation promises the result.'
                        citations = @(@{
                            path = 'src/lib.rs'; line = 1; endLine = 1; owner = 'pub fn ready()'
                            sourceRole = 'rustItemDoc'; excerpt = '/// Reports readiness.'
                        })
                        incidentalReason = $null; decisiveClause = 'Reports readiness.'
                        citationDecisiveClauses = @()
                        observationStrength = 'exact'; passingCounterexample = $null
                        inspectedAuthorityRuleIds = @(); missingPremise = $null
                        claimScope = 'runtimeBehavior'
                    })
                    callingTestIds = @(); unlinkedReason = $null
                    testPerspectives = @(@{
                        testId = 'T000001'; subjectScopeId = 'repository'; perspective = 'internal'
                    })
                    unresolvedCallerReason = $null; reviewReason = $null
                    clarificationGroup = $null
                    candidateRole = $null; candidateDisposition = $null
                }

            })
            testInventory = @(@{
                id = 'T000001'; name = 'checks_ready'; kind = 'unit'; language = 'rust'
                path = 'src/lib.rs'; line = 3; endLine = 5; repositoryRevision = 'unversioned'
                directAssertionIds = @('A000001'); sharedAssertionIds = @()
                assertionCount = 1; incidentalOnly = $false
            })
            diagnostics = @(@{
                kind = 'conditionalAssertion'; path = 'src/lib.rs'; line = 4
                detail = 'Assertion A000001 is conditionally compiled.'
            })
            corrections = @(); consistencyDiagnostics = @(@{
                priority = 'medium'; kind = 'repeatedShortRationale'
                assertionIds = @('A000001'); detail = 'The rationale repeats without a site-specific premise.'
            })
            semanticReview = $null
            contractProfile = $null
        }
        Test-AuditRecord -Schema 'summary' -Record $summary | Should -BeTrue
        $pinnedSelection = @{
            baseRef = 'refs/heads/main'; headRef = 'refs/heads/feature'; comparison = 'merge-base'
            baseRevision = 'a' * 40; headRevision = 'b' * 40
            changedFiles = @(@{
                path = 'tests/cases.rs'; previousPath = $null
                oldChangedLines = @(4); newChangedLines = @()
            })
            selectedTests = @(@{
                id = 'T000001'; name = 'checks_ready'; path = 'tests/cases.rs'
                line = 2; endLine = 5; reason = 'Old-side deletion intersected the surviving test.'
            })
            deletedTests = @()
        }
        $summary.selection = $pinnedSelection
        $details.selection = $pinnedSelection
        Test-AuditRecord -Schema 'summary' -Record $summary | Should -BeTrue
        Test-AuditRecord -Schema 'details' -Record $details | Should -BeTrue
        $detailsSchema = Get-Content -LiteralPath (
            Join-Path $script:Skill 'schemas\details.schema.json'
        ) -Raw | ConvertFrom-Json
        $declaredLabelProperties = $detailsSchema.'$defs'.classification.properties.labels.items.properties
        $nativeLabelProperties = @(
            'classification', 'evidenceStatus', 'observedFact', 'rationale',
            'citations', 'inspectedAuthorityRuleIds', 'missingPremise',
            'incidentalReason', 'decisiveClause', 'citationDecisiveClauses',
            'observationStrength', 'passingCounterexample', 'claimScope'
        )
        $declaredPropertyNames = @($declaredLabelProperties.PSObject.Properties.Name)
        foreach ($propertyName in $nativeLabelProperties) {
            $declaredPropertyNames | Should -Contain $propertyName
        }
        $details.assertionTrace[0].classification.labels[0].citationDecisiveClauses = @(
            'Reports readiness.'
        )
        Test-AuditRecord -Schema 'details' -Record $details | Should -BeTrue
        $summary.schemaVersion = 8
        Test-AuditRecord -Schema 'summary' -Record $summary | Should -BeFalse
        $summary.schemaVersion = 10
        Test-AuditRecord -Schema 'details' -Record $details | Should -BeTrue
        $missingClarificationCount = $summary.Clone()
        $missingClarificationCount.Remove('clarificationRequestCount')
        Test-AuditRecord -Schema 'summary' -Record $missingClarificationCount | Should -BeFalse
        $summary.finalResponseAllowed = $false
        Test-AuditRecord -Schema 'summary' -Record $summary | Should -BeFalse
        $summary.status = 'reviewRequired'
        $summary.nextAction = 'reviewCounterexamples'
        $summary.semanticReviewRequired = $true
        $summary.counterexampleReviewCount = 1
        Test-AuditRecord -Schema 'summary' -Record $summary | Should -BeTrue
        $missingTestInventory = $details.Clone()
        $missingTestInventory.Remove('testInventory')
        Test-AuditRecord -Schema 'details' -Record $missingTestInventory | Should -BeFalse
        $invalidAssertionDetails = $details.Clone()
        $invalidAssertionDetails.assertionTrace = @(@{})
        Test-AuditRecord -Schema 'details' -Record $invalidAssertionDetails | Should -BeFalse
        $invalidTestDetails = $details.Clone()
        $invalidTestDetails.testInventory = @(@{})
        Test-AuditRecord -Schema 'details' -Record $invalidTestDetails | Should -BeFalse
        $invalidGroupDetails = $details.Clone()
        $invalidGroupClassification = $details.assertionTrace[0].classification.Clone()
        $invalidGroupDetails.assertionTrace = @(@{
            assertion = $details.assertionTrace[0].assertion
            classification = $invalidGroupClassification
        })
        $invalidGroupClassification.reviewReason =
            'Documentation clarification: Which readiness policy applies?'
        $invalidGroupClassification.clarificationGroup = @{
            id = '_readiness-policy'; question = 'Which readiness policy applies?'
            rationale = 'Both requests depend on the same public policy.'
        }
        Test-AuditRecord -Schema 'details' -Record $invalidGroupDetails | Should -BeFalse
    }

    It 'validates audit-bound clarification group overlays' {
        $record = @{
            schemaVersion = 1; auditId = 'audit'; snapshotSha256 = 'a' * 64
            groups = @(@{
                id = 'invalid-manifest'; question = 'Should invalid manifests fail?'
                rationale = 'Both cases exercise the same governing public behavior.'
                assertionIds = @('A000004', 'A000008')
            })
        }
        Test-AuditRecord -Schema 'clarification-group-overlay' -Record $record | Should -BeTrue
        $record.groups[0].assertionIds = @('A000004')
        Test-AuditRecord -Schema 'clarification-group-overlay' -Record $record | Should -BeFalse
    }

    It 'validates a completed audit comparison without selecting a winner' {
        $run = @{
            auditId = 'audit'; snapshotSha256 = 'a' * 64; contentSha256 = 'b' * 64
            indexSha256 = 'c' * 64; toolVersion = '0.1.0'; rubricVersion = '3'
            contractProfileSha256 = 'd' * 64; contractProfileName = $null
            contractProfileInterface = $null
            repositoryRevision = 'unversioned'; testCount = 1; assertionCount = 1
            correctionCount = 0; candidateCount = 1
        }
        $record = @{
            schemaVersion = 7; comparableContent = $true; sameContractProfile = $true
            left = $run; right = $run; commonActiveAssertionCount = 1
            matchedAssertionCount = 1; exactLabelAgreementCount = 1
            exactLabelAgreementRate = 1; observedFactDifferenceCount = 0
            changedRationaleCount = 0
            changedEvidenceStatusCount = 0; changedReviewReasonCount = 0
            decisiveClauseDifferenceCount = 0; observationStrengthDifferenceCount = 0
            passingCounterexampleDifferenceCount = 0; candidateRoleDifferenceCount = 0
            callerSetDifferenceCount = 0; denominatorDifferenceCount = 0
            testPerspectiveDifferenceCount = 0; testPerspectiveDifferences = @()
            leftOnlySites = @(); rightOnlySites = @(); transitionMatrix = @()
            denominatorDifferences = @()
            authorityRuleUsage = @{ left = @{}; right = @{} }; authorityRuleTransitions = @()
            authorityPolicyDifferenceCount = 0; authorityPolicyDifferences = @()
            noCountedAssertionTests = @{ leftOnly = @(); rightOnly = @(); both = @() }
            incidentalOnlyTests = @{ leftOnly = @(); rightOnly = @(); both = @() }
            agreementSampleAssertionKeys = @('source:1:1'); reviewQueue = @()
        }
        Test-AuditRecord -Schema 'comparison' -Record $record | Should -BeTrue
    }
}
