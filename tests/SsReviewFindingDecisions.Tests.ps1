#Requires -Version 7.6

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $true

BeforeAll {
    $script:Native = (Get-Command ss-ai -CommandType Application -ErrorAction Stop | Select-Object -First 1).Source
    $script:Root = Join-Path ([IO.Path]::GetTempPath()) (
        'ss-review-finding-decisions-' + [guid]::NewGuid().ToString('N')
    )
    [void] [IO.Directory]::CreateDirectory($script:Root)

    # Capture streams separately so failed commands cannot masquerade as JSON success.
    function Invoke-DecisionWorkflow {
        param([string[]] $Arguments)

        $start = [Diagnostics.ProcessStartInfo]::new($script:Native)
        $start.UseShellExecute = $false
        $start.RedirectStandardOutput = $true
        $start.RedirectStandardError = $true
        foreach ($argument in @('workflow') + $Arguments) { $start.ArgumentList.Add($argument) }
        $process = [Diagnostics.Process]::Start($start)
        try {
            # Drain both pipes while the child runs so a full pipe cannot block its exit.
            $stdout = $process.StandardOutput.ReadToEndAsync()
            $stderr = $process.StandardError.ReadToEndAsync()
            $process.WaitForExit()
            return @{
                ExitCode = $process.ExitCode
                Output = $stdout.GetAwaiter().GetResult()
                Error = $stderr.GetAwaiter().GetResult()
            }
        } finally {
            $process.Dispose()
        }
    }

    function Write-DecisionJson {
        param([string] $Path, $Value)

        [IO.File]::WriteAllText($Path, (ConvertTo-Json -InputObject $Value -Depth 100), [Text.UTF8Encoding]::new($false))
    }

    function Read-Success {
        param($Result)

        if ($Result.ExitCode -ne 0) { throw "Native workflow failed: $($Result.Error)" }
        return (ConvertFrom-Json -InputObject $Result.Output -AsHashtable -ErrorAction Stop)
    }

    # Prepares native Phase 5 inputs and returns the active manifest plus the
    # exact shard publication paths owned by the coordinator.
    function New-ClassificationPass {
        $source = Read-Success (Invoke-DecisionWorkflow -Arguments @(
            'verify-source', '--session-state', $script:Work
        ))
        $scopePath = Join-Path $script:Work 'scope.md'
        $focusPath = Join-Path $script:Work 'focus-001.md'
        $manifestPath = Join-Path $script:Work 'review-work\manifest.json'
        $inventoryPath = Join-Path $script:Work 'inventory.json'
        $groupsPath = Join-Path $script:Work 'groups.json'
        $filterDecisionsPath = Join-Path $script:Work 'review-work\filter-decisions.json'
        $overviewPath = Join-Path $script:Work 'overview.md'
        $outputDirectory = Join-Path $script:Work 'classification-shards'
        [void] [IO.Directory]::CreateDirectory((Split-Path -Parent $manifestPath))
        [IO.File]::WriteAllText($scopePath, 'Review mode: change' + [Environment]::NewLine, [Text.UTF8Encoding]::new($false))
        [IO.File]::WriteAllText($focusPath, '# Correctness' + [Environment]::NewLine, [Text.UTF8Encoding]::new($false))
        [IO.File]::WriteAllText(
            $overviewPath,
            '# Content overview' + [Environment]::NewLine,
            [Text.UTF8Encoding]::new($false)
        )
        $sourcePaths = @(
            Join-Path $script:Work 'src\one.rs'
            Join-Path $script:Work 'src\two.rs'
        )
        $files = @(
            @{ path = $sourcePaths[0]; sizeBytes = 1; change = 'modified' }
            @{ path = $sourcePaths[1]; sizeBytes = 1; change = 'modified' }
        )
        $groups = @(
            @{ groupId = 'group-001'; files = @($files[0]) }
            @{ groupId = 'group-002'; files = @($files[1]) }
        )
        Write-DecisionJson -Path $inventoryPath -Value $files
        Write-DecisionJson -Path $groupsPath -Value $groups
        Write-DecisionJson -Path $filterDecisionsPath -Value @{
            schemaVersion = 2
            focusAreas = @(@{ focusAreaId = 'focus-001'; fileName = 'focus-001.md' })
            groups = @(
                @{
                    groupId = 'group-001'
                    files = @($files[0])
                    inspectedFileContents = $false
                    decisions = @(@{
                        focusAreaId = 'focus-001'
                        relevant = $true
                        reason = 'The file is covered.'
                    })
                }
                @{
                    groupId = 'group-002'
                    files = @($files[1])
                    inspectedFileContents = $false
                    decisions = @(@{
                        focusAreaId = 'focus-001'
                        relevant = $true
                        reason = 'The file is covered.'
                    })
                }
            )
        }
        Write-DecisionJson -Path $manifestPath -Value @{
            schemaVersion = 4
            sourceGeneration = $source.generation
            inventoryPath = $inventoryPath
            fileGroupsPath = $groupsPath
            focusAreaQueuePath = Join-Path $script:Work 'focus-area-queue.json'
            filterManifestPath = Join-Path $script:Work 'review-filter\manifest.json'
            filterDecisionsPath = $filterDecisionsPath
            scopePath = $scopePath
            overviewPath = $overviewPath
            includePreExisting = $false
            repositoryInstructions = $false
            repositoryRoot = $source.sourceRoot
            reviewers = @(
                @{
                    reviewerId = 'focus-001-p01'
                    focusAreaId = 'focus-001'
                    focusArea = $focusPath
                    shardIndex = 1
                    shardCount = 2
                    assignedGroupIds = @('group-001')
                    fileGroupQueuePath = Join-Path $script:Work 'focus-001-p01.json'
                    dispatch = 'review'
                }
                @{
                    reviewerId = 'focus-001-p02'
                    focusAreaId = 'focus-001'
                    focusArea = $focusPath
                    shardIndex = 2
                    shardCount = 2
                    assignedGroupIds = @('group-002')
                    fileGroupQueuePath = Join-Path $script:Work 'focus-001-p02.json'
                    dispatch = 'review'
                }
            )
        }
        $result = Read-Success (Invoke-DecisionWorkflow -Arguments @(
            'audit-prepare-classification-shards'
            '--session-state', $script:Work
            '--artifact-path', $script:Artifact
            '--decisions-path', $script:Journal
            '--manifest-path', $manifestPath
            '--scope-path', $scopePath
            '--output-directory', $outputDirectory
            '--max-items', '2'
            '--max-bytes', '65536'
        ))
        $activePath = Join-Path $outputDirectory 'active-pass.json'
        $active = ConvertFrom-Json -InputObject ([IO.File]::ReadAllText($activePath)) -AsHashtable
        $manifest = ConvertFrom-Json -InputObject ([IO.File]::ReadAllText($active.manifestPath)) -AsHashtable
        $prepared = Read-Success (Invoke-DecisionWorkflow -Arguments @(
            'prepare-next-classification-shards'
            '--manifest-path', $active.manifestPath
            '--session-state', $script:Work
            '--output-directory', (Join-Path $outputDirectory 'attempts')
            '--skill-root', (Join-Path $PSScriptRoot '..\skills\ss-review')
            '--expected-generation', "$($source.generation)"
        ))
        foreach ($item in $prepared.items) {
            $binding = Invoke-DecisionWorkflow -Arguments @(
                'bind-dispatch', '--pool', 'classification-shards',
                '--manifest-path', $active.manifestPath,
                '--batch-id', $prepared.claimBatchId,
                '--receipt-sha256', $prepared.receiptSha256,
                '--attempt-key', $item.attemptName,
                '--agent-id', "agent-$($item.attemptName)",
                '--runtime-name', $item.attemptName
            )
            $null = Read-Success $binding
            $resolution = Invoke-DecisionWorkflow -Arguments @(
                'resolve-dispatch', '--pool', 'classification-shards',
                '--manifest-path', $active.manifestPath,
                '--attempt-key', $item.attemptName,
                '--outcome', 'failed',
                '--agent-id', "agent-$($item.attemptName)"
            )
            $null = Read-Success $resolution
        }
        $bindings = @{
            BatchId = $prepared.claimBatchId
            ReceiptSha256 = $prepared.receiptSha256
            Items = @($prepared.items)
        }
        return @{
            Result = $result
            ActivePath = $activePath
            ManifestPath = $active.manifestPath
            Manifest = $manifest
            FocusPath = $focusPath
            Dispatch = $bindings
        }
    }
}

AfterAll {
    if ([IO.Directory]::Exists($script:Root)) {
        [IO.Directory]::Delete($script:Root, $true)
    }
}

Describe 'Native finding decision commands' {
    BeforeEach {
        $script:Work = Join-Path $script:Root ([guid]::NewGuid().ToString('N'))
        [void] [IO.Directory]::CreateDirectory($script:Work)
        $script:Artifact = Join-Path $script:Work 'findings.json'
        $script:Journal = Join-Path $script:Work 'decisions.json'
        $script:Output = Join-Path $script:Work 'approved.json'
        $script:Item = Join-Path $script:Work 'item.json'
        $null = Read-Success (Invoke-DecisionWorkflow -Arguments @(
            'prepare-source'
            '--session-state', $script:Work
            '--kind', 'directorySnapshot'
            '--source-root', $script:Work
        ))
        $findings = foreach ($id in @('F1', 'F2')) {
            @{
                schemaVersion = 1; id = $id; origin = 'reviewer'; sourceFindingIds = @()
                title = 'Problem'; description = 'Details'; reasoning = 'Evidence'; consequence = 'Impact'
                recommendedAction = 'Fix'; anchor = @{ kind = 'file'; path = 'src/lib.rs' }
            }
        }
        Write-DecisionJson -Path $script:Artifact -Value @{ schemaVersion = 1; kind = 'consolidated'; findings = @($findings); removed = @() }
    }

    It 'preserves policy classification and human decisions across native calls' {
        $pollArgs = @('audit-poll-classification', '--artifact-path', $script:Artifact, '--decisions-path', $script:Journal)
        $buildArgs = @('approved', 'build', '--path', $script:Artifact, '--decisions-path', $script:Journal, '--output-path', $script:Output)
        $poll = Read-Success (Invoke-DecisionWorkflow -Arguments $pollArgs)
        $poll.finding.id | Should -BeExactly 'F1'
        $poll.remainingCount | Should -Be 2
        foreach ($entry in @(
            @{ findingId = 'F1'; decision = 'auto-approved' }
            @{ findingId = 'F2'; decision = 'needs-audit' }
        )) {
            Write-DecisionJson -Path $script:Item -Value $entry
            $result = Invoke-DecisionWorkflow -Arguments @(
                'audit-add-decisions', '--path', $script:Journal, '--item-path', $script:Item
                '--recorded-utc', '2024-05-06T09:10:11Z', '--policy-classification'
            )
            (Read-Success $result).recorded | Should -Be @($entry.findingId)
        }
        $poll = Read-Success (Invoke-DecisionWorkflow -Arguments $pollArgs)
        $poll.isComplete | Should -BeTrue
        $poll.auditFindingIds | Should -Be @('F2')
        $blocked = Invoke-DecisionWorkflow -Arguments $buildArgs
        $blocked.ExitCode | Should -Not -Be 0
        $blocked.Output | Should -BeNullOrEmpty
        Test-Path -LiteralPath $script:Output | Should -BeFalse
        Write-DecisionJson -Path $script:Item -Value @{ findingId = 'F2'; decision = 'approved' }
        $decision = Invoke-DecisionWorkflow -Arguments @(
            'audit-add-decisions', '--path', $script:Journal, '--item-path', $script:Item
            '--recorded-utc', '2024-05-06T09:10:11Z'
        )
        (Read-Success $decision).recorded | Should -Be @('F2')
        $summary = Read-Success (Invoke-DecisionWorkflow -Arguments $buildArgs)
        $summary.approved | Should -Be 2
        $summary.autoApproved | Should -Be 1
        $summary.manuallyApproved | Should -Be 1
        $summary.findingId | Should -Be @('F1', 'F2')
        $document = ConvertFrom-Json -InputObject ([IO.File]::ReadAllText($script:Output)) -AsHashtable
        $document.findings.Count | Should -Be 2
    }

    It 'refuses incomplete audit and unmatched capture arguments without writing' {
        $buildArgs = @('approved', 'build', '--path', $script:Artifact, '--decisions-path', $script:Journal, '--output-path', $script:Output)
        foreach ($case in @(
            @{ Extra = @() }
            @{ Extra = @('--context-path', (Join-Path $script:Work 'capture.json')) }
            @{ Extra = @('--repository-path', $script:Work) }
        )) {
            $result = Invoke-DecisionWorkflow -Arguments ($buildArgs + $case.Extra)
            $result.ExitCode | Should -Not -Be 0
            $result.Output | Should -BeNullOrEmpty
            Test-Path -LiteralPath $script:Output | Should -BeFalse
        }
    }

    It 'publishes an empty set without a decision journal' {
        Write-DecisionJson -Path $script:Artifact -Value @{ schemaVersion = 1; kind = 'consolidated'; findings = @(); removed = @() }
        $result = Read-Success (Invoke-DecisionWorkflow -Arguments @(
            'approved', 'build', '--path', $script:Artifact, '--decisions-path', $script:Journal, '--output-path', $script:Output
        ))
        $result.approved | Should -Be 0
        $result.findingId.Count | Should -Be 0
        $result.unanchoredFinding.Count | Should -Be 0
        $document = ConvertFrom-Json -InputObject ([IO.File]::ReadAllText($script:Output)) -AsHashtable
        $document.findings.Count | Should -Be 0
    }

    It 'rejects simultaneous individual and plan inputs without changing the journal' {
        Write-DecisionJson -Path $script:Journal -Value @{ schemaVersion = 1; decisions = @() }
        Write-DecisionJson -Path $script:Item -Value @{ findingId = 'F1'; decision = 'approved' }
        $plan = Join-Path $script:Work 'plan.json'
        Write-DecisionJson -Path $plan -Value @{
            schemaVersion = 1; decisions = @(@{ findingId = 'F2'; decision = 'approved' })
        }
        $before = [Convert]::ToBase64String([IO.File]::ReadAllBytes($script:Journal))
        $result = Invoke-DecisionWorkflow -Arguments @(
            'audit-add-decisions', '--path', $script:Journal, '--item-path', $script:Item, '--plan-path', $plan
            '--recorded-utc', '2024-05-06T09:10:11Z'
        )
        $result.ExitCode | Should -Not -Be 0
        $result.Output | Should -BeNullOrEmpty
        [Convert]::ToBase64String([IO.File]::ReadAllBytes($script:Journal)) | Should -BeExactly $before
    }

    It 'repairs shard plan validation before publishing and commits the exact retry idempotently' {
        $pass = New-ClassificationPass
        $pass.Manifest.usedFocusAreaPaths | Should -Be @($pass.FocusPath)
        $pass.Manifest.inputs.focusAreas.Count | Should -Be 1
        $shard = $pass.Manifest.shards[0]
        $draft = Join-Path (Split-Path -Parent $shard.stagingDecisionPath) 'draft.json'
        Write-DecisionJson -Path $draft -Value @{
            schemaVersion = 1
            decisions = @(
                @{ findingId = 'F1'; decision = 'auto-approved'; reason = ' ' }
                @{ findingId = 'F2'; decision = 'needs-audit'; reason = 'No direct trace exists.' }
            )
        }
        $writeArgs = @(
            'plan-write', '--kind', 'decisions'
            '--path', $shard.stagingDecisionPath
            '--draft-path', $draft
            '--shard-manifest-path', $pass.ManifestPath
            '--shard-id', $shard.shardId
        )
        $invalid = Invoke-DecisionWorkflow -Arguments $writeArgs
        $invalid.ExitCode | Should -Not -Be 0
        Test-Path -LiteralPath $shard.stagingDecisionPath | Should -BeFalse

        Write-DecisionJson -Path $draft -Value @{
            schemaVersion = 1
            decisions = @(
                @{ findingId = 'F1'; decision = 'auto-approved'; reason = "$($pass.FocusPath): exact guideline" }
                @{ findingId = 'F2'; decision = 'needs-audit'; reason = 'No direct trace exists.' }
            )
        }
        $written = Read-Success (Invoke-DecisionWorkflow -Arguments $writeArgs)
        $written.status | Should -BeExactly 'Written'
        $written.itemCount | Should -Be 2

        $commitArgs = @(
            'audit-add-decisions'
            '--path', $script:Journal
            '--plan-path', $shard.stagingDecisionPath
            '--recorded-utc', '2024-05-06T09:10:11Z'
            '--policy-classification'
            '--shard-manifest-path', $pass.ManifestPath
            '--shard-id', $shard.shardId
        )
        $commit = Read-Success (Invoke-DecisionWorkflow -Arguments $commitArgs)
        $commit.recorded | Should -Be @('F1', 'F2')
        $commit.replayed.Count | Should -Be 0
        $retry = Read-Success (Invoke-DecisionWorkflow -Arguments $commitArgs)
        $retry.recorded.Count | Should -Be 0
        $retry.replayed | Should -Be @('F1', 'F2')
        $poll = Read-Success (Invoke-DecisionWorkflow -Arguments @(
            'audit-poll-classification'
            '--artifact-path', $script:Artifact
            '--decisions-path', $script:Journal
        ))
        $poll.isComplete | Should -BeTrue
        $poll.auditFindingIds | Should -Be @('F2')
    }

    It 'commits a stopped-worker subset and retires its pass when re-sharding' {
        $pass = New-ClassificationPass
        $shard = $pass.Manifest.shards[0]
        $draft = Join-Path (Split-Path -Parent $shard.stagingDecisionPath) 'partial-draft.json'
        Write-DecisionJson -Path $draft -Value @{
            schemaVersion = 1
            decisions = @(
                @{ findingId = 'F1'; decision = 'auto-approved'; reason = "$($pass.FocusPath): exact guideline" }
            )
        }
        Read-Success (Invoke-DecisionWorkflow -Arguments @(
            'plan-write', '--kind', 'decisions'
            '--path', $shard.stagingDecisionPath
            '--draft-path', $draft
            '--shard-manifest-path', $pass.ManifestPath
            '--shard-id', $shard.shardId
            '--allow-partial-subset'
        )) | Out-Null
        $commit = Read-Success (Invoke-DecisionWorkflow -Arguments @(
            'audit-add-decisions'
            '--path', $script:Journal
            '--plan-path', $shard.stagingDecisionPath
            '--recorded-utc', '2024-05-06T09:10:11Z'
            '--policy-classification'
            '--shard-manifest-path', $pass.ManifestPath
            '--shard-id', $shard.shardId
            '--allow-partial-subset'
        ))
        $commit.partialSubset | Should -BeTrue
        $commit.recorded | Should -Be @('F1')

        $next = New-ClassificationPass
        $next.Manifest.passId | Should -Not -BeExactly $pass.Manifest.passId
        $next.Manifest.shards[0].findingIds | Should -Be @('F2')
        $retired = Invoke-DecisionWorkflow -Arguments @(
            'audit-add-decisions'
            '--path', $script:Journal
            '--plan-path', $shard.stagingDecisionPath
            '--recorded-utc', '2024-05-06T09:10:12Z'
            '--policy-classification'
            '--shard-manifest-path', $pass.ManifestPath
            '--shard-id', $shard.shardId
            '--allow-partial-subset'
        )
        $retired.ExitCode | Should -Not -Be 0
    }

    It 'rejects a shard commit after a bound focus-area snapshot changes' {
        $pass = New-ClassificationPass
        $shard = $pass.Manifest.shards[0]
        $draft = Join-Path (Split-Path -Parent $shard.stagingDecisionPath) 'draft.json'
        Write-DecisionJson -Path $draft -Value @{
            schemaVersion = 1
            decisions = @(
                @{ findingId = 'F1'; decision = 'auto-approved'; reason = 'Exact trace.' }
                @{ findingId = 'F2'; decision = 'needs-audit'; reason = 'No direct trace exists.' }
            )
        }
        Read-Success (Invoke-DecisionWorkflow -Arguments @(
            'plan-write', '--kind', 'decisions'
            '--path', $shard.stagingDecisionPath
            '--draft-path', $draft
            '--shard-manifest-path', $pass.ManifestPath
            '--shard-id', $shard.shardId
        )) | Out-Null
        [IO.File]::AppendAllText(
            $pass.FocusPath,
            'Changed after preparation.' + [Environment]::NewLine,
            [Text.UTF8Encoding]::new($false)
        )
        $result = Invoke-DecisionWorkflow -Arguments @(
            'audit-add-decisions'
            '--path', $script:Journal
            '--plan-path', $shard.stagingDecisionPath
            '--recorded-utc', '2024-05-06T09:10:11Z'
            '--policy-classification'
            '--shard-manifest-path', $pass.ManifestPath
            '--shard-id', $shard.shardId
        )
        $result.ExitCode | Should -Not -Be 0
        Test-Path -LiteralPath $script:Journal | Should -BeFalse
    }
}
