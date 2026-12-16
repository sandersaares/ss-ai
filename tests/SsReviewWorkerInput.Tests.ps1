#Requires -Version 7.6

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $true

BeforeAll {
    $script:SkillRoot = [IO.Path]::GetFullPath((Join-Path $PSScriptRoot '..\skills\ss-review'))
    $schema = ConvertFrom-Json -InputObject ([IO.File]::ReadAllText(
        (Join-Path $script:SkillRoot 'schemas/workflow-data.schema.json')
    )) -AsHashtable
    $schema['$ref'] = '#/$defs/sharedReadPage'
    $script:PageSchema = ConvertTo-Json -InputObject $schema -Depth 100 -Compress
    $schema['$ref'] = '#/$defs/sharedReadPackedPage'
    $script:PackedPageSchema = ConvertTo-Json -InputObject $schema -Depth 100 -Compress
    $schema['$ref'] = '#/$defs/workerAssignment'
    $script:WorkerAssignmentSchema = ConvertTo-Json -InputObject $schema -Depth 100 -Compress

    # Exhausts a fixed fixture with an operation bound, checking exact reconstruction and the byte budget.
    function Read-AllSharedPages {
        param([string] $AssignmentPath, [string] $Id)
        $text = [Text.StringBuilder]::new()
        $offset = 0
        for ($attempt = 0; $attempt -lt 1000; $attempt++) {
            $read = Invoke-WorkerRead -AssignmentPath $AssignmentPath -DocumentId $Id -Offset $offset
            $read.exitCode | Should -Be 0 -Because $read.errors
            $script:NativePageReads++
            [Text.Encoding]::UTF8.GetByteCount($read.output) | Should -BeLessOrEqual (16KB + 2)
            Test-Json -Json $read.output -Schema $script:PageSchema -ErrorAction Stop | Should -BeTrue
            $page = ConvertFrom-Json -InputObject $read.output -AsHashtable
            $page.contentOffset | Should -Be $offset
            $null = $text.Append($page.content)
            if ($page.complete) { return $text.ToString() }
            $page.nextOffset | Should -BeGreaterThan $offset
            $offset = $page.nextOffset
        }
        throw 'Fixture did not finish within its operation bound.'
    }

    # Capture the native command's console output as a caller in a separate process would.
    function Invoke-NativeWorkflowCommand {
        param([string[]] $Arguments, [string] $Namespace = 'workflow')
        $native = (Get-Command ss-ai -CommandType Application -ErrorAction Stop | Select-Object -First 1).Source
        $start = [Diagnostics.ProcessStartInfo]::new($native)
        $start.UseShellExecute = $false
        $start.RedirectStandardOutput = $true
        $start.RedirectStandardError = $true
        $start.StandardOutputEncoding = [Text.UTF8Encoding]::new($false, $true)
        $start.StandardErrorEncoding = [Text.UTF8Encoding]::new($false, $true)
        foreach ($argument in @($Namespace) + $Arguments) {
            $start.ArgumentList.Add($argument)
        }
        $process = [Diagnostics.Process]::Start($start)
        try {
            $output = $process.StandardOutput.ReadToEndAsync()
            $errors = $process.StandardError.ReadToEndAsync()
            $process.WaitForExit()
            @{
                exitCode = $process.ExitCode
                output = $output.GetAwaiter().GetResult()
                errors = $errors.GetAwaiter().GetResult()
            }
        } finally { $process.Dispose() }
    }

    function Invoke-WorkerRead {
        param([string] $AssignmentPath, [string] $DocumentId, [int] $Offset)
        Invoke-NativeWorkflowCommand -Arguments @(
            'worker-document', '--assignment-path', $AssignmentPath, '--document-id', $DocumentId, '--offset', "$Offset"
        )
    }

    # Establishes the durable Stage 1 miss that authorizes initial focus-area dispatch.
    function New-TestConfirmedFocusPreparation {
        param([string] $SessionState, [string] $SkillRoot, [string] $RepositoryRoot)
        $sourceRoot = if ($RepositoryRoot) { $RepositoryRoot } else { $SessionState }
        $source = Invoke-NativeWorkflowCommand @(
            'prepare-source', '--session-state', $SessionState, '--kind', 'directorySnapshot',
            '--source-root', $sourceRoot
        )
        $source.exitCode | Should -Be 0 -Because $source.errors
        $originalInstructions = $env:COPILOT_CUSTOM_INSTRUCTIONS_DIRS
        $env:COPILOT_CUSTOM_INSTRUCTIONS_DIRS = ''
        try {
            $snapshotArguments = @(
                'snapshot-instructions', '--session-state', $SessionState, '--skill-root', $SkillRoot
            )
            if ($RepositoryRoot) {
                $snapshotArguments += @(
                    '--repository-root', $RepositoryRoot,
                    '--repository-instruction', 'AGENTS.md'
                )
            }
            $snapshot = Invoke-NativeWorkflowCommand $snapshotArguments
            $snapshot.exitCode | Should -Be 0 -Because $snapshot.errors
            $snapshotResult = $snapshot.output | ConvertFrom-Json -AsHashtable
            $cache = Invoke-NativeWorkflowCommand @(
                'restore-focus-area-cache',
                '--session-state', $SessionState,
                '--input-directory', $snapshotResult.sourceDirectory,
                '--skill-root', $SkillRoot,
                '--recipe-path', (Join-Path $SkillRoot 'prepare-focus-areas.md'),
                '--cache-directory', (Join-Path $TestDrive "cache-$([guid]::NewGuid().ToString('N'))"),
                '--generator-profile', 'test',
                '--freshness-days', '7'
            )
            $cache.exitCode | Should -Be 0 -Because $cache.errors
            $restore = $cache.output | ConvertFrom-Json -AsHashtable
            $restore.status | Should -Be 'Miss'
            @{
                PreparationIdentity = $restore.preparationIdentity
                Snapshot = $snapshotResult
                Restore = $restore
            }
        } finally {
            if ($null -eq $originalInstructions) {
                Remove-Item Env:COPILOT_CUSTOM_INSTRUCTIONS_DIRS -ErrorAction SilentlyContinue
            } else {
                $env:COPILOT_CUSTOM_INSTRUCTIONS_DIRS = $originalInstructions
            }
        }
    }

    # Establishes the native session state that authorizes a replacement focus-area owner.
    function New-TestActiveFocusGeneration {
        param([string] $SessionState, [string] $SkillRoot)
        $preparation = New-TestConfirmedFocusPreparation `
            -SessionState $SessionState -SkillRoot $SkillRoot
        $originalInstructions = $env:COPILOT_CUSTOM_INSTRUCTIONS_DIRS
        $env:COPILOT_CUSTOM_INSTRUCTIONS_DIRS = ''
        try {
            $begin = Invoke-NativeWorkflowCommand @(
                'begin-focus-area-generation', '--session-state', $SessionState,
                '--preparation-identity', $preparation.PreparationIdentity
            )
            $begin.exitCode | Should -Be 0 -Because $begin.errors
            @{
                PreparationIdentity = $preparation.PreparationIdentity
                Generation = ($begin.output | ConvertFrom-Json -AsHashtable)
            }
        } finally {
            if ($null -eq $originalInstructions) {
                Remove-Item Env:COPILOT_CUSTOM_INSTRUCTIONS_DIRS -ErrorAction SilentlyContinue
            } else {
                $env:COPILOT_CUSTOM_INSTRUCTIONS_DIRS = $originalInstructions
            }
        }
    }

    function Invoke-PackedWorkerRead {
        param(
            [string] $AssignmentPath,
            [string] $DocumentId,
            [int] $Offset = 0,
            [int] $MaxBytes = 8192
        )
        $arguments = @(
            'worker-document', '--assignment-path', $AssignmentPath, '--all', '--max-bytes', "$MaxBytes"
        )
        if ($DocumentId) { $arguments += @('--document-id', $DocumentId, '--offset', "$Offset") }
        Invoke-NativeWorkflowCommand -Arguments $arguments
    }

    # Creates an assignment through the same file-based native interface used by workers.
    function New-TestWorkerAssignment {
        param(
            [string] $Phase, [string] $SessionState, [string] $ScopePath, [string] $OutputDirectory,
            [string] $ManifestPath, [string] $ReviewerId, [switch] $Resume,
            [string] $ShardManifestPath, [string] $ShardId,
            [switch] $RepositoryInstructions, [switch] $IncludePreExisting,
            [string] $FilterManifestPath, [string] $GroupId,
            [string] $ContinuationPath,
            [string] $SkillRoot = $script:SkillRoot
        )
        $assignmentSessionState = $SessionState
        if ($Phase -ieq 'focusAreas' -and
            -not (Test-Path -LiteralPath (Join-Path $SessionState 'focus-area-generation.json'))) {
            $assignmentSessionState = Join-Path `
                $script:TestOutput "focus-stage-one-$([guid]::NewGuid().ToString('N'))"
            $null = New-Item -ItemType Directory -Path $assignmentSessionState
            $null = New-TestConfirmedFocusPreparation `
                -SessionState $assignmentSessionState -SkillRoot $SkillRoot
        }
        if (Test-Path -LiteralPath (Join-Path $assignmentSessionState 'review-source.json')) {
            $source = Invoke-NativeWorkflowCommand @(
                'verify-source', '--session-state', $assignmentSessionState
            )
        } else {
            $source = Invoke-NativeWorkflowCommand @(
                'prepare-source', '--session-state', $assignmentSessionState,
                '--kind', 'directorySnapshot', '--source-root', $assignmentSessionState
            )
        }
        $source.exitCode | Should -Be 0 -Because $source.errors
        if ($Resume -and $Phase -ieq 'review' -and $ManifestPath -and $ReviewerId) {
            $manifest = Get-Content -LiteralPath $ManifestPath -Raw | ConvertFrom-Json -AsHashtable
            $queue = Get-Content -LiteralPath $manifest.focusAreaQueuePath -Raw |
                ConvertFrom-Json -AsHashtable
            $hasAttempt = @($queue.claimed | Where-Object {
                $_.reviewerId -eq $ReviewerId -and $_.attemptName
            }).Count -gt 0
            if (-not $hasAttempt) {
                $initialAttemptDirectory = Join-Path $assignmentSessionState 'initial-reviewer-attempts'
                $initial = Invoke-NativeWorkflowCommand @(
                    'prepare-next-reviewers', '--manifest-path', $ManifestPath,
                    '--session-state', $assignmentSessionState,
                    '--output-directory', $initialAttemptDirectory,
                    '--skill-root', $SkillRoot, '--count', '1'
                )
                $initial.exitCode | Should -Be 0 -Because $initial.errors
                $initial = $initial.output | ConvertFrom-Json -AsHashtable
                $attempt = @($initial.items | Where-Object reviewerId -EQ $ReviewerId |
                    Select-Object -First 1)
                $attempt | Should -Not -BeNullOrEmpty
                $binding = Invoke-NativeWorkflowCommand @(
                    'bind-dispatch', '--pool', 'reviewers',
                    '--manifest-path', $ManifestPath,
                    '--batch-id', $initial.claimBatchId,
                    '--receipt-sha256', $initial.receiptSha256,
                    '--attempt-key', $attempt.attemptName,
                    '--agent-id', "agent-$($attempt.attemptName)",
                    '--runtime-name', $attempt.attemptName
                )
                $binding.exitCode | Should -Be 0 -Because $binding.errors
                $resolution = Invoke-NativeWorkflowCommand @(
                    'resolve-dispatch', '--pool', 'reviewers',
                    '--manifest-path', $ManifestPath,
                    '--attempt-key', $attempt.attemptName,
                    '--outcome', 'failed',
                    '--agent-id', "agent-$($attempt.attemptName)"
                )
                $resolution.exitCode | Should -Be 0 -Because $resolution.errors
                Remove-Item -LiteralPath $initialAttemptDirectory -Recurse -Force
            }
        }
        $arguments = @(
            'worker-assignment', '--phase', $Phase, '--session-state', $assignmentSessionState,
            '--scope-path', $ScopePath, '--output-directory', $OutputDirectory, '--skill-root', $SkillRoot
        )
        if ($ManifestPath) { $arguments += @('--manifest-path', $ManifestPath) }
        if ($ShardManifestPath) { $arguments += @('--shard-manifest-path', $ShardManifestPath) }
        if ($ShardId) { $arguments += @('--shard-id', $ShardId) }
        if ($ReviewerId) { $arguments += @('--reviewer-id', $ReviewerId) }
        if ($FilterManifestPath) { $arguments += @('--filter-manifest-path', $FilterManifestPath) }
        if ($GroupId) { $arguments += @('--group-id', $GroupId) }
        if ($ContinuationPath) { $arguments += @('--continuation-path', $ContinuationPath) }
        if ($Resume) { $arguments += '--resume' }
        if ($RepositoryInstructions) { $arguments += '--repository-instructions' }
        if ($IncludePreExisting) { $arguments += '--include-pre-existing' }
        $result = Invoke-NativeWorkflowCommand $arguments
        if ($result.exitCode -ne 0) { throw $result.errors }
        ConvertFrom-Json -InputObject $result.output -AsHashtable
    }

    function New-TestFilteredWork {
        param(
            [string] $Root, [string] $InventoryPath, [string] $GroupsPath, [string] $AreasPath,
            [string] $ScopePath, [string] $OutputDirectory, [string] $ArtifactDirectory,
            [int] $MaxGroupsPerReviewer = 2,
            [string] $FilterDirectoryName = 'review-filter',
            [switch] $RepositoryInstructions,
            [switch] $IncludePreExisting
        )
        $overviewPath = Join-Path $Root 'content-overview.md'
        $filterDirectory = if ([IO.Path]::IsPathRooted($FilterDirectoryName)) {
            $FilterDirectoryName
        } else {
            Join-Path $Root $FilterDirectoryName
        }
        $source = Invoke-NativeWorkflowCommand @(
            'prepare-source', '--session-state', $Root, '--kind', 'directorySnapshot',
            '--source-root', $Root
        )
        $source.exitCode | Should -Be 0 -Because $source.errors
        $filterArguments = @(
            'create-review-filter', '--scope-path', $ScopePath, '--overview-path', $overviewPath,
            '--inventory-path', $InventoryPath, '--file-groups-path', $GroupsPath,
            '--focus-area-directory', $AreasPath, '--repository-root', $Root,
            '--output-directory', $filterDirectory, '--session-state', $Root
        )
        if ($RepositoryInstructions) { $filterArguments += '--repository-instructions' }
        if ($IncludePreExisting) { $filterArguments += '--include-pre-existing' }
        $created = Invoke-NativeWorkflowCommand $filterArguments
        $created.exitCode | Should -Be 0 -Because $created.errors
        $filter = $created.output | ConvertFrom-Json -AsHashtable
        $manifest = [IO.File]::ReadAllText($filter.manifestPath) | ConvertFrom-Json -AsHashtable
        while ($true) {
            $claim = Invoke-NativeWorkflowCommand @('next-review-item', '--queue-path', $filter.queuePath)
            $claim.exitCode | Should -Be 0 -Because $claim.errors
            $item = ($claim.output | ConvertFrom-Json -AsHashtable)
            if ($item.exhausted) { break }
            $attempt = Join-Path $filterDirectory "worker-$($item.item.groupId)"
            $assignment = New-TestWorkerAssignment -Phase filter -SessionState $Root `
                -ScopePath $manifest.scopePath -OutputDirectory $attempt `
                -FilterManifestPath $filter.manifestPath -GroupId $item.item.groupId `
                -RepositoryInstructions:$RepositoryInstructions `
                -IncludePreExisting:$IncludePreExisting
            $binding = Invoke-NativeWorkflowCommand @(
                'bind-dispatch', '--pool', 'filter-groups',
                '--manifest-path', $filter.manifestPath,
                '--batch-id', $assignment.claimBatchId,
                '--receipt-sha256', $assignment.receiptSha256,
                '--attempt-key', $assignment.attemptName,
                '--agent-id', "agent-$($assignment.attemptName)",
                '--runtime-name', $assignment.attemptName
            )
            $binding.exitCode | Should -Be 0 -Because $binding.errors
            $draftPath = Join-Path $attempt 'decision.json'
            [IO.File]::WriteAllText($draftPath, (ConvertTo-Json -InputObject @{
                schemaVersion = 2
                groupId = $item.item.groupId
                inspectedFileContents = $false
                decisions = @($manifest.focusAreas | ForEach-Object {
                    @{ focusAreaId = $_.focusAreaId; relevant = $true; reason = 'Plausibly applicable.' }
                })
            } -Depth 30), [Text.UTF8Encoding]::new($false))
            $record = Invoke-NativeWorkflowCommand @(
                'record-filter-decision', '--manifest-path', $filter.manifestPath,
                '--assignment-path', $assignment.assignmentPath, '--decision-path', $draftPath
            )
            $record.exitCode | Should -Be 0 -Because $record.errors
            $resolution = Invoke-NativeWorkflowCommand @(
                'resolve-dispatch', '--pool', 'filter-groups',
                '--manifest-path', $filter.manifestPath,
                '--attempt-key', $assignment.attemptName,
                '--outcome', 'completed',
                '--agent-id', "agent-$($assignment.attemptName)"
            )
            $resolution.exitCode | Should -Be 0 -Because $resolution.errors
        }
        $seal = Invoke-NativeWorkflowCommand @(
            'validate-review-filter', '--manifest-path', $filter.manifestPath, '--seal'
        )
        $seal.exitCode | Should -Be 0 -Because $seal.errors
        $work = Invoke-NativeWorkflowCommand @(
            'create-review-work', '--filter-manifest-path', $filter.manifestPath,
            '--artifact-directory', $ArtifactDirectory, '--output-directory', $OutputDirectory,
            '--max-groups-per-reviewer', "$MaxGroupsPerReviewer"
        )
        $work.exitCode | Should -Be 0 -Because $work.errors
        @{ Filter = $filter; Work = ($work.output | ConvertFrom-Json -AsHashtable) }
    }

    # Reads or records measurements through the native diagnostics command.
    function Invoke-TestInputDiagnostics {
        param([string] $Path, [string] $Record, [int] $Count = 1)
        $arguments = @('diagnostics', '--path', $Path)
        if ($Record) { $arguments += @('--record', $Record, '--count', "$Count") }
        $result = Invoke-NativeWorkflowCommand -Namespace context -Arguments $arguments
        if ($result.exitCode -ne 0) { throw $result.errors }
        ConvertFrom-Json -InputObject $result.output -AsHashtable
    }

    # Restores only state that prepared-worker tests mutate; sealed input paths stay unchanged.
    function Restore-TestSharedState {
        [IO.File]::Copy(
            (Join-Path $script:SharedBackup 'scope.md'),
            $script:Scope,
            $true
        )
        foreach ($name in @('review-work', 'review-filter', 'findings')) {
            $destination = Join-Path $script:SharedState $name
            if (Test-Path -LiteralPath $destination) {
                Remove-Item -LiteralPath $destination -Recurse -Force
            }
            Copy-Item -LiteralPath (Join-Path $script:SharedBackup $name) `
                -Destination $destination -Recurse -Force
        }
    }

    $script:LongText = ("quoted `"text`" \ $([char]::ConvertFromUtf32(0x1f642))`n" * 2500) + ('x' * 25000)
    $script:SharedState = Join-Path $TestDrive "session space O'Brien $([char]0xe9) shared"
    $null = New-Item -ItemType Directory -Path $script:SharedState -Force
    $script:SharedBackup = Join-Path $TestDrive 'worker-input-backup'
    $null = New-Item -ItemType Directory -Path $script:SharedBackup -Force
    $script:Scope = Join-Path $script:SharedState 'scope.md'
    [IO.File]::WriteAllText($script:Scope, 'Review the current diff in the fixture repository.')
    [IO.File]::WriteAllText((Join-Path $script:SharedState 'references.md'), 'Inspect the fixture design.')
    [IO.File]::WriteAllText((Join-Path $script:SharedState 'content-overview.md'), $script:LongText)
    $areas = Join-Path $script:SharedState 'fixture-focus-areas'
    $null = New-Item -ItemType Directory -Path $areas -Force
    [IO.File]::WriteAllText((Join-Path $areas 'guidance.md'), $script:LongText)
    $file = Join-Path $script:SharedState 'source.rs'
    $inventory = @(@{ path = $file; sizeBytes = 10; change = 'modified' })
    $groups = @(@{ groupId = 'group-001'; files = $inventory })
    $script:InventoryPath = Join-Path $script:SharedState 'file-inventory.json'
    $script:GroupsPath = Join-Path $script:SharedState 'file-inventory-grouped.json'
    $script:AreasPath = $areas
    [IO.File]::WriteAllText(
        $script:InventoryPath,
        (ConvertTo-Json -InputObject $inventory -Depth 20 -Compress),
        [Text.UTF8Encoding]::new($false)
    )
    [IO.File]::WriteAllText(
        $script:GroupsPath,
        (ConvertTo-Json -InputObject $groups -Depth 20 -Compress),
        [Text.UTF8Encoding]::new($false)
    )
    $prepared = New-TestFilteredWork -Root $script:SharedState `
        -InventoryPath $script:InventoryPath -GroupsPath $script:GroupsPath `
        -AreasPath $script:AreasPath -ScopePath $script:Scope `
        -OutputDirectory (Join-Path $script:SharedState 'review-work') `
        -ArtifactDirectory (Join-Path $script:SharedState 'findings')
    $script:SharedWork = $prepared.Work
    $script:SharedFilter = $prepared.Filter
    [IO.File]::Copy($script:Scope, (Join-Path $script:SharedBackup 'scope.md'))
    foreach ($name in @('review-work', 'review-filter', 'findings')) {
        Copy-Item -LiteralPath (Join-Path $script:SharedState $name) `
            -Destination (Join-Path $script:SharedBackup $name) -Recurse
    }
}

Describe 'Prepared bounded worker inputs' {
    It 'requires shard selectors only for auto-approval assignments' {
        $missing = Invoke-NativeWorkflowCommand @(
            'worker-assignment', '--phase', 'autoApprove',
            '--session-state', $script:TestOutput,
            '--scope-path', $script:Scope,
            '--manifest-path', (Join-Path $script:TestOutput 'review-work\manifest.json'),
            '--output-directory', (Join-Path $script:TestOutput 'missing-shard-assignment'),
            '--skill-root', $script:SkillRoot
        )
        $missing.exitCode | Should -Not -Be 0

        $foreign = Invoke-NativeWorkflowCommand @(
            'worker-assignment', '--phase', 'references',
            '--session-state', $script:TestOutput,
            '--scope-path', $script:Scope,
            '--shard-manifest-path', (Join-Path $script:TestOutput 'manifest.json'),
            '--shard-id', 'shard-001',
            '--output-directory', (Join-Path $script:TestOutput 'foreign-shard-assignment'),
            '--skill-root', $script:SkillRoot
        )
        $foreign.exitCode | Should -Not -Be 0
    }

    BeforeEach {
        $script:NativePageReads = 0
        $script:State = $script:SharedState
        Restore-TestSharedState
        $script:TestOutput = Join-Path $TestDrive "worker-output-$([guid]::NewGuid().ToString('N'))"
        $null = New-Item -ItemType Directory -Path $script:TestOutput -Force
        $script:Work = $script:SharedWork
        $script:Filter = $script:SharedFilter
        $script:BoundScope = (
            [IO.File]::ReadAllText($script:Work.manifestPath) | ConvertFrom-Json -AsHashtable
        ).scopePath
    }

    It 'claims one durable reviewer attempt through prepare-next-reviewers' {
        $outputDirectory = Join-Path $script:TestOutput 'batch-reviewers'
        $result = Invoke-NativeWorkflowCommand @(
            'prepare-next-reviewers',
            '--manifest-path', $script:Work.manifestPath,
            '--session-state', $script:State,
            '--output-directory', $outputDirectory,
            '--skill-root', $script:SkillRoot,
            '--count', '1',
            '--max-bytes', '65536'
        )
        $result.exitCode | Should -Be 0 -Because $result.errors
        $batch = $result.output | ConvertFrom-Json -AsHashtable
        $batch.claimedCount | Should -Be 1
        @($batch.items).Count | Should -Be 1
        $batch.items[0].attemptName | Should -Match '-attempt-001$'
        $batch.items[0].dispatchPrompt | Should -Match 'complete: true'
        $batch.source.generation | Should -Be 1
        $batch.items[0].dispatchPrompt | Should -Not -Match 'NESTED_TASK_DISPATCH_REQUIRED'
        $manifest = [IO.File]::ReadAllText($script:Work.manifestPath) |
            ConvertFrom-Json -AsHashtable
        $queue = [IO.File]::ReadAllText($manifest.focusAreaQueuePath) |
            ConvertFrom-Json -AsHashtable
        $queue.schemaVersion | Should -Be 2
        @($queue.claimed).Count | Should -Be 1
        $queue.claimed[0].attemptName | Should -BeExactly $batch.items[0].attemptName
    }

    It 'claims one durable filter attempt through prepare-next-filter-groups' {
        $filterDirectory = Join-Path $script:TestOutput 'batch-filter'
        $created = Invoke-NativeWorkflowCommand @(
            'create-review-filter',
            '--scope-path', $script:Scope,
            '--overview-path', (Join-Path $script:State 'content-overview.md'),
            '--inventory-path', $script:InventoryPath,
            '--file-groups-path', $script:GroupsPath,
            '--focus-area-directory', $script:AreasPath,
            '--repository-root', $script:State,
            '--output-directory', $filterDirectory,
            '--session-state', $script:State
        )
        $created.exitCode | Should -Be 0 -Because $created.errors
        $filter = $created.output | ConvertFrom-Json -AsHashtable
        $result = Invoke-NativeWorkflowCommand @(
            'prepare-next-filter-groups',
            '--filter-manifest-path', $filter.manifestPath,
            '--session-state', $script:State,
            '--output-directory', (Join-Path $script:TestOutput 'batch-filter-workers'),
            '--skill-root', $script:SkillRoot,
            '--count', '1',
            '--max-bytes', '65536'
        )
        $result.exitCode | Should -Be 0 -Because $result.errors
        $batch = $result.output | ConvertFrom-Json -AsHashtable
        $batch.claimedCount | Should -Be 1
        @($batch.items).Count | Should -Be 1
        $batch.items[0].attemptName | Should -Match '^group-001-attempt-001$'
        $batch.items[0].dispatchPrompt | Should -Not -Match 'NESTED_TASK_DISPATCH_REQUIRED'
        $queue = [IO.File]::ReadAllText($filter.queuePath) | ConvertFrom-Json -AsHashtable
        $queue.schemaVersion | Should -Be 2
        @($queue.claimed).Count | Should -Be 1
        $queue.claimed[0].attemptName | Should -BeExactly $batch.items[0].attemptName
    }

    It 'reports live progress and prepares a reconciled writeup assignment' {
        $manifest = [IO.File]::ReadAllText($script:Work.manifestPath) |
            ConvertFrom-Json -AsHashtable
        $reviewer = $manifest.reviewers[0]
        $claim = Invoke-NativeWorkflowCommand @(
            'next-review-item', '--queue-path', $manifest.focusAreaQueuePath
        )
        $claim.exitCode | Should -Be 0 -Because $claim.errors
        $progressPath = Join-Path $script:State 'review-progress\focus-001.md'
        $started = Invoke-NativeWorkflowCommand @(
            'start-review', '--output-directory', (Join-Path $script:State 'findings'),
            '--reviewer-id', $reviewer.reviewerId, '--focus-area', $reviewer.focusArea,
            '--inventory-path', $manifest.inventoryPath,
            '--file-groups-path', $manifest.fileGroupsPath,
            '--queue-path', $reviewer.fileGroupQueuePath,
            '--progress-path', $progressPath, '--resume'
        )
        $started.exitCode | Should -Be 0 -Because $started.errors
        $start = $started.output | ConvertFrom-Json -AsHashtable
        $start.progressPath | Should -BeExactly ([IO.Path]::GetFullPath($progressPath))
        $start.progressExists | Should -BeFalse

        $batchPath = Join-Path $script:TestOutput 'review-batch.json'
        $reviewedGroups = @(
            [IO.File]::ReadAllText($manifest.fileGroupsPath) |
                ConvertFrom-Json -AsHashtable
        )
        $reviewedPath = $reviewedGroups[0].files[0].path
        [IO.File]::WriteAllText($batchPath, (ConvertTo-Json -Depth 20 -InputObject @{
            schemaVersion = 3; groupId = 'group-001'
            assessments = @(@{
                groupId = 'group-001'; path = $reviewedPath
                disposition = 'reviewed'; scope = ''; reason = ''
            })
            findingIds = @()
            pendingFindings = @(@{ assessment = 'The retry state does not advance.' })
        }), [Text.UTF8Encoding]::new($false))
        $completed = Invoke-NativeWorkflowCommand @(
            'complete-review-batch', '--queue-path', $reviewer.fileGroupQueuePath,
            '--inventory-path', $manifest.inventoryPath,
            '--file-groups-path', $manifest.fileGroupsPath,
            '--artifact-path', $reviewer.artifactPath, '--batch-path', $batchPath,
            '--claim-next', '--complete-when-exhausted'
        )
        $completed.exitCode | Should -Be 0 -Because $completed.errors

        $writeupId = @((($completed.output | ConvertFrom-Json).writeupIds))[0]
        $stagingPath = Join-Path $script:State "staging\focus-001\$writeupId.json"
        $pending = Invoke-NativeWorkflowCommand @(
            'get-pending-writeup', '--queue-path', $reviewer.fileGroupQueuePath,
            '--writeup-id', $writeupId, '--staging-path', $stagingPath
        )
        $pending.exitCode | Should -Be 0 -Because $pending.errors
        $pendingResult = $pending.output | ConvertFrom-Json -AsHashtable
        $pendingResult.stagingExists | Should -BeFalse
        $pendingResult.stagingValidJson | Should -BeFalse

        $prepared = Invoke-NativeWorkflowCommand @(
            'prepare-writeup-assignments', '--manifest-path', $script:Work.manifestPath,
            '--session-state', $script:State,
            '--output-directory', (Join-Path $script:TestOutput 'writeup-workers'),
            '--skill-root', $script:SkillRoot,
            '--item', "focus-001:$writeupId"
        )
        $prepared.exitCode | Should -Be 0 -Because $prepared.errors
        $batch = $prepared.output | ConvertFrom-Json -AsHashtable
        @($batch.prepared).Count | Should -Be 1
        $batch.prepared[0].dispatchPrompt | Should -Match "Bounded 'writeup' task"
        $expectedStagingPath = Join-Path $batch.prepared[0].outputDirectory 'finding.json'
        $batch.prepared[0].stagingPath | Should -BeExactly ([IO.Path]::GetFullPath($expectedStagingPath))
        $writeupPrompt = Read-AllSharedPages `
            -AssignmentPath $batch.prepared[0].assignmentPath -Id prompt
        $native = (Get-Command ss-ai -CommandType Application -ErrorAction Stop |
            Select-Object -First 1).Source.Replace("'", "''")
        $writeupPrompt | Should -Match ([regex]::Escape(
            "& '$native' workflow get-pending-writeup"
        ))
        $writeupPrompt | Should -Match ([regex]::Escape(
            "& '$native' workflow add-finding"
        ))
    }

    It 'prepares a private cluster adjudication and learning summary' {
        $reviewerDirectory = Join-Path $script:TestOutput 'adjudication-findings'
        $null = New-Item -ItemType Directory -Path $reviewerDirectory -Force
        foreach ($entry in @(
            @{ Reviewer = 'reviewer-a'; Id = 'finding-001' }
            @{ Reviewer = 'reviewer-b'; Id = 'finding-002' }
        )) {
            [IO.File]::WriteAllText((Join-Path $reviewerDirectory "$($entry.Reviewer).json"),
                (ConvertTo-Json -Depth 20 -InputObject @{
                    schemaVersion = 3; kind = 'reviewer'; reviewerId = $entry.Reviewer
                    focusArea = 'correctness'
                    findings = @(@{
                        schemaVersion = 1; id = $entry.Id
                        sourceFindingIds = @($entry.Id); origin = 'reviewer'
                        title = 'Canonical finding'
                        description = 'Description'
                        reasoning = 'Reasoning'
                        consequence = 'Consequence'
                        recommendedAction = 'Recommendation'
                        anchor = @{ kind = 'file'; path = 'src/main.rs' }
                    })
                    removed = @(); writeupReceipts = @()
                }), [Text.UTF8Encoding]::new($false))
        }
        $candidatesPath = Join-Path $script:TestOutput 'merge-candidates.json'
        [IO.File]::WriteAllText($candidatesPath, (ConvertTo-Json -Depth 20 -InputObject @{
            schemaVersion = 1; clusters = @(@{ findingIds = @('finding-001', 'finding-002') })
        }), [Text.UTF8Encoding]::new($false))
        $prepared = Invoke-NativeWorkflowCommand @(
            'prepare-adjudicator-assignments', '--candidates-path', $candidatesPath,
            '--reviewer-directory', $reviewerDirectory, '--session-state', $script:State,
            '--scope-path', $script:Scope, '--output-directory',
            (Join-Path $script:TestOutput 'adjudication-workers'),
            '--skill-root', $script:SkillRoot, '--cluster-index', '0'
        )
        $prepared.exitCode | Should -Be 0 -Because $prepared.errors
        $adjudication = $prepared.output | ConvertFrom-Json -AsHashtable
        @($adjudication.prepared).Count | Should -Be 1
        $adjudication.prepared[0].dispatchPrompt | Should -Match "Bounded 'adjudicate' task"
        Test-Path -LiteralPath $adjudication.prepared[0].assignmentPath | Should -BeTrue
        $adjudicatorPrompt = Read-AllSharedPages `
            -AssignmentPath $adjudication.prepared[0].assignmentPath -Id prompt
        $native = (Get-Command ss-ai -CommandType Application -ErrorAction Stop |
            Select-Object -First 1).Source.Replace("'", "''")
        $adjudicatorPrompt | Should -Match ([regex]::Escape(
            "& '$native' workflow read-cluster-findings"
        ))
        $adjudicatorPrompt | Should -Not -Match 'Get-Command ss-ai'

        $summaryPath = Join-Path $script:TestOutput 'learning-summary.json'
        $summary = Invoke-NativeWorkflowCommand @(
            'learning-summary', '--session-state', $script:State, '--output-path', $summaryPath
        )
        $summary.exitCode | Should -Be 0 -Because $summary.errors
        $bounded = $summary.output | ConvertFrom-Json -AsHashtable
        $bounded.hasLearningSignals | Should -BeTrue
        $bounded.outputPath | Should -BeExactly ([IO.Path]::GetFullPath($summaryPath))
        Test-Path -LiteralPath $summaryPath | Should -BeTrue
    }

    It 'orders recovery before initial reads and compaction reloads for <Phase> with Resume=<Resume>' -ForEach @(
        @{ Phase = 'references'; Resume = $false }
        @{ Phase = 'fileGroups'; Resume = $false }
        @{ Phase = 'focusAreas'; Resume = $false }
        @{ Phase = 'overview'; Resume = $false }
        @{ Phase = 'review'; Resume = $false }
        @{ Phase = 'review'; Resume = $true }
    ) {
        $parameters = @{
            Phase = $Phase; SessionState = $script:State; ScopePath = $script:Scope
            OutputDirectory = Join-Path $script:TestOutput 'attempt'
        }
        if ($Phase -eq 'review') {
            $parameters.ManifestPath = $script:Work.manifestPath
            $parameters.ReviewerId = 'focus-001'
            $parameters.Resume = $Resume
            $parameters.ScopePath = $script:BoundScope
        }
        $result = New-TestWorkerAssignment @parameters
        $dispatch = $result.dispatchPrompt.Replace("`r`n", "`n")
        $assignment = [IO.File]::ReadAllText($result.assignmentPath) | ConvertFrom-Json -AsHashtable
        $result.source.sourceRoot | Should -BeExactly $assignment.sourceRoot
        $result.source.generation | Should -Be $assignment.sourceGeneration
        @($dispatch -split "`n").Count | Should -Be 3
        $dispatch | Should -Match 'Page with --all until complete: true'
        $dispatch | Should -Not -Match 'NESTED_TASK_DISPATCH_REQUIRED'
        $dispatch | Should -Not -Match 'Apply this recovery policy to initial reads and compaction reloads'
        $prompt = Read-AllSharedPages -AssignmentPath $result.assignmentPath -Id prompt
        $prompt | Should -Match '# Recovery policy'
        $prompt | Should -Match 'Read ordinary files with native view tools'
        $prompt | Should -Match 'read-spill --path'
        if ($Phase -ne 'focusAreas') {
            foreach ($directive in @(
                'NESTED_TASK_DISPATCH_REQUIRED',
                'replacement leaf'
            )) {
                $dispatch | Should -Not -Match ([regex]::Escape($directive))
            }
        }
        $dispatch | Should -Not -Match 'On errors stop and report'
    }

    It 'accepts case-insensitive phase <Phase> and records <Canonical>' -ForEach @(
        @{ Phase = 'References'; Canonical = 'references' }
        @{ Phase = 'FILEGROUPS'; Canonical = 'fileGroups' }
        @{ Phase = 'FocusAreas'; Canonical = 'focusAreas' }
        @{ Phase = 'OVERVIEW'; Canonical = 'overview' }
        @{ Phase = 'Review'; Canonical = 'review' }
    ) {
        $parameters = @{
            Phase = $Phase; SessionState = $script:State; ScopePath = $script:Scope
            OutputDirectory = Join-Path $script:TestOutput "case-attempt-$Canonical"
        }
        if ($Canonical -eq 'review') {
            $parameters.ManifestPath = $script:Work.manifestPath
            $parameters.ReviewerId = 'focus-001'
            $parameters.ScopePath = $script:BoundScope
        }
        $result = New-TestWorkerAssignment @parameters
        $assignment = ConvertFrom-Json -InputObject ([IO.File]::ReadAllText($result.assignmentPath)) -AsHashtable
        $assignment.phase | Should -BeExactly $Canonical
    }

    It 'binds a filter assignment to the immutable group, scope and catalog' {
        $filterDirectory = Join-Path $script:TestOutput 'single-filter'
        $created = Invoke-NativeWorkflowCommand @(
            'create-review-filter',
            '--scope-path', $script:Scope,
            '--overview-path', (Join-Path $script:State 'content-overview.md'),
            '--inventory-path', $script:InventoryPath,
            '--file-groups-path', $script:GroupsPath,
            '--focus-area-directory', $script:AreasPath,
            '--repository-root', $script:State,
            '--output-directory', $filterDirectory,
            '--session-state', $script:State
        )
        $created.exitCode | Should -Be 0 -Because $created.errors
        $filter = $created.output | ConvertFrom-Json -AsHashtable
        $manifest = [IO.File]::ReadAllText($filter.manifestPath) | ConvertFrom-Json -AsHashtable
        $result = New-TestWorkerAssignment -Phase filter -SessionState $script:State `
            -ScopePath $manifest.scopePath -OutputDirectory (Join-Path $script:TestOutput 'filter-replacement') `
            -FilterManifestPath $filter.manifestPath -GroupId 'group-001'
        $assignment = [IO.File]::ReadAllText($result.assignmentPath) | ConvertFrom-Json -AsHashtable
        $assignment.phase | Should -BeExactly 'filter'
        $assignment.groupId | Should -BeExactly 'group-001'
        @($assignment.documents.id) | Should -Be @(
            'prompt', 'scope', 'workflowData', 'focusAreaCatalog', 'overview'
        )
        ($assignment.documents | Where-Object id -eq 'scope').path | Should -BeExactly $manifest.scopePath
        ($assignment.documents | Where-Object id -eq 'focusAreaCatalog').path |
            Should -BeExactly $manifest.catalogPath
        $result.dispatchPrompt | Should -Match 'Bounded ''filter'' task \(group-001\)'
        $result.dispatchPrompt | Should -Match 'complete: true'
        $result.dispatchPrompt | Should -Not -Match 'NESTED_TASK_DISPATCH_REQUIRED'
        $result.dispatchPrompt | Should -Not -Match 'Apply this recovery policy to initial reads and compaction reloads'
        $filterPrompt = Read-AllSharedPages -AssignmentPath $result.assignmentPath -Id prompt
        foreach ($directive in @(
            'NESTED_TASK_DISPATCH_REQUIRED',
            'write_agent',
            'ss-review-prep-nested',
            'replacement leaf'
        )) {
            $filterPrompt | Should -Not -Match ([regex]::Escape($directive))
        }
    }

    It 'adds private shard context when a reviewer receives one partition of a focus area' {
        $secondFile = @{ path = Join-Path $script:State 'second.rs'; sizeBytes = 7; change = 'modified' }
        $inventory = @(
            @{ path = Join-Path $script:State 'source.rs'; sizeBytes = 10; change = 'modified' }
            $secondFile
        )
        $groups = @(
            @{ groupId = 'group-001'; files = @($inventory[0]) }
            @{ groupId = 'group-002'; files = @($inventory[1]) }
        )
        $inventoryPath = Join-Path $script:TestOutput 'sharded-inventory.json'
        $groupsPath = Join-Path $script:TestOutput 'sharded-groups.json'
        [IO.File]::WriteAllText(
            $inventoryPath,
            (ConvertTo-Json -InputObject $inventory -Depth 20 -Compress),
            [Text.UTF8Encoding]::new($false)
        )
        [IO.File]::WriteAllText(
            $groupsPath,
            (ConvertTo-Json -InputObject $groups -Depth 20 -Compress),
            [Text.UTF8Encoding]::new($false)
        )
        $flowRoot = Join-Path $script:TestOutput 'sharded-flow'
        [IO.Directory]::CreateDirectory($flowRoot) | Out-Null
        $scope = Join-Path $flowRoot 'scope.md'
        [IO.File]::WriteAllText($scope, 'Review mode: change')
        [IO.File]::WriteAllText((Join-Path $flowRoot 'content-overview.md'), $script:LongText)
        [IO.File]::WriteAllText((Join-Path $flowRoot 'references.md'), '# References')
        $prepared = New-TestFilteredWork -Root $script:State -InventoryPath $inventoryPath `
            -GroupsPath $groupsPath -AreasPath $script:AreasPath `
            -ScopePath $scope -OutputDirectory (Join-Path $script:TestOutput 'sharded-review-work') `
            -ArtifactDirectory (Join-Path $script:TestOutput 'sharded-findings') `
            -MaxGroupsPerReviewer 1 `
            -FilterDirectoryName (Join-Path $script:TestOutput 'sharded-review-filter')
        $sharded = $prepared.Work
        $manifest = ConvertFrom-Json -InputObject ([IO.File]::ReadAllText($sharded.manifestPath)) -AsHashtable
        $reviewer = $manifest.reviewers[0]
        $reviewer.shardIndex | Should -Be 1
        $reviewer.shardCount | Should -Be 2
        $reviewer.assignedGroupIds | Should -Be @('group-001')

        $assignment = New-TestWorkerAssignment -Phase review `
            -SessionState $script:State -ScopePath $manifest.scopePath -ManifestPath $sharded.manifestPath `
            -ReviewerId $reviewer.reviewerId -OutputDirectory (Join-Path $script:TestOutput 'sharded-attempt')
        $prompt = Read-AllSharedPages -AssignmentPath $assignment.assignmentPath -Id prompt
        $prompt | Should -Match 'Shard context: 1/2; this worker reviews only its private queue''s 1 assigned groups\.'
        $prompt | Should -Match ([regex]::Escape($reviewer.fileGroupQueuePath))
        $journal = ConvertFrom-Json -InputObject ([IO.File]::ReadAllText($reviewer.fileGroupQueuePath)) -AsHashtable
        $journal.schemaVersion | Should -Be 7
        $journal.assignedGroupIds | Should -Be @('group-001')
    }

    It 'provides bounded initial reads and materialized guidance for original and resumed reviewers' {
        foreach ($resume in @($false, $true)) {
            $result = New-TestWorkerAssignment -Phase review `
                -SessionState $script:State -ScopePath $script:BoundScope -ManifestPath $script:Work.manifestPath `
                -ReviewerId focus-001 -Resume:$resume -OutputDirectory (Join-Path $script:TestOutput "attempt-$resume")
            $assignment = ConvertFrom-Json -InputObject ([IO.File]::ReadAllText($result.assignmentPath)) -AsHashtable
            $assignment.resume | Should -BeTrue -Because 'first dispatch retains the prepared artifact and journal'
            ($assignment.documents | Where-Object { $_.id -eq 'prompt' }).sizeBytes | Should -BeGreaterThan 20KB
            $assignment.sourceRoot | Should -Not -BeNullOrEmpty
            $assignment.sourceGeneration | Should -Be 1
            $assignment.pinnedCommit | Should -BeNullOrEmpty
            $result.source.sourceRoot | Should -BeExactly $assignment.sourceRoot
            $result.source.generation | Should -Be $assignment.sourceGeneration
            Read-AllSharedPages -AssignmentPath $result.assignmentPath -Id prompt | Should -Match "O'Brien"
            $assignment.documents.id | Should -Not -Contain 'pr-context'
            Read-AllSharedPages -AssignmentPath $result.assignmentPath -Id overview | Should -BeExactly $script:LongText
            Read-AllSharedPages -AssignmentPath $result.assignmentPath -Id focusArea | Should -BeExactly $script:LongText
            $prompt = Read-AllSharedPages -AssignmentPath $result.assignmentPath -Id prompt
            $prompt | Should -Match "O'Brien"
            $prompt | Should -Not -Match '\{\{[^}]+\}\}'
            $prompt | Should -Match ([regex]::Escape($script:Work.inventoryPath))
            $data = Read-AllSharedPages -AssignmentPath $result.assignmentPath -Id workflowData
            $expectedData = @(
                [IO.File]::ReadAllText((Join-Path $script:SkillRoot 'workflow-data.md'))
                [IO.File]::ReadAllText((Join-Path $script:SkillRoot 'data-guides\review-coverage.md'))
            ) -join "`n`n"
            # The shared atomic writer uses LF on every host; no other source text may change.
            $data | Should -BeExactly $expectedData.Replace("`r`n", "`n")
            $data | Should -Not -Match 'Comment authorship|Reference expansion|Finding plans|Audit records|Focus-area maps'
            $manifest = ConvertFrom-Json -InputObject ([IO.File]::ReadAllText($script:Work.manifestPath)) -AsHashtable
            $reviewer = $manifest.reviewers[0]
            $artifactResult = Invoke-NativeWorkflowCommand @(
                'initialize-finding', '--output-directory', (Join-Path $script:State 'findings'),
                '--reviewer-id', 'focus-001', '--focus-area', $reviewer.focusArea,
                '--queue-path', $reviewer.fileGroupQueuePath, '--resume'
            )
            $artifactResult.exitCode | Should -Be 0 -Because $artifactResult.errors
            $artifact = ConvertFrom-Json -InputObject $artifactResult.output -AsHashtable
            $artifact.resumedExisting | Should -BeTrue
            $journalBefore = [IO.File]::ReadAllText($reviewer.fileGroupQueuePath)
            $queueResult = Invoke-NativeWorkflowCommand @(
                'initialize-review-queue', '--inventory-path', $script:Work.inventoryPath,
                '--file-groups-path', $script:Work.fileGroupsPath,
                '--queue-path', $reviewer.fileGroupQueuePath, '--resume'
            )
            $queueResult.exitCode | Should -Be 0 -Because $queueResult.errors
            $queue = ConvertFrom-Json -InputObject $queueResult.output -AsHashtable
            $queue.queuePath | Should -BeExactly $reviewer.fileGroupQueuePath
            [IO.File]::ReadAllText($reviewer.fileGroupQueuePath) | Should -BeExactly $journalBefore
            $native = (Get-Command ss-ai -CommandType Application -ErrorAction Stop | Select-Object -First 1).Source
            $readCommand = ($result.dispatchPrompt -split "`n" |
                Where-Object { $_ -like "& *workflow worker-document --assignment-path *" } |
                Select-Object -First 1)
            $expectedExecutable = "'$($native.Replace("'", "''"))'"
            $expectedAssignment = "'$($result.assignmentPath.Replace("'", "''"))'"
            $readCommand | Should -BeExactly "& $expectedExecutable workflow worker-document --assignment-path $expectedAssignment --all"
            $result.dispatchPrompt | Should -Not -Match '#Requires -Version 7\.6|Set-StrictMode'
            $start = [Diagnostics.ProcessStartInfo]::new((Get-Process -Id $PID).Path)
            $start.UseShellExecute = $false
            $start.RedirectStandardOutput = $true
            $start.RedirectStandardError = $true
            # Prove the generated bootstrap command runs without ss-ai on PATH.
            $start.Environment['PATH'] = ''
            foreach ($argument in @('-NoProfile', '-NonInteractive', '-Command', $readCommand)) {
                $start.ArgumentList.Add($argument)
            }
            $process = [Diagnostics.Process]::Start($start)
            try {
                $output = $process.StandardOutput.ReadToEndAsync()
                $errors = $process.StandardError.ReadToEndAsync()
                $process.WaitForExit()
                $process.ExitCode | Should -Be 0 -Because $errors.GetAwaiter().GetResult()
                $first = $output.GetAwaiter().GetResult() | ConvertFrom-Json -AsHashtable
            } finally { $process.Dispose() }
            Test-Json -Json (ConvertTo-Json -InputObject $first -Depth 100 -Compress) `
                -Schema $script:PackedPageSchema -ErrorAction Stop | Should -BeTrue
            $first.documents.Count | Should -BeGreaterThan 0
            $first.documents[0].contentOffset | Should -Be 0
            $first.complete | Should -BeFalse
        }
        $preparedCounts = (Invoke-TestInputDiagnostics -Path $script:State).counts
        $runCounts = (Invoke-TestInputDiagnostics -Path $script:TestOutput).counts
        ($preparedCounts.firstReadFailures + $runCounts.firstReadFailures) | Should -Be 0
        ($preparedCounts.setupCalls + $runCounts.setupCalls) | Should -Be 3
        ($preparedCounts.documentReadCalls + $runCounts.documentReadCalls) |
            Should -Be ($script:NativePageReads + 2)
    }

    It 'reconstructs every assigned document with worker-document --all' {
        $result = New-TestWorkerAssignment -Phase fileGroups `
            -SessionState $script:State -ScopePath $script:Scope `
            -OutputDirectory (Join-Path $script:TestOutput 'packed')
        $contents = @{}
        $documentId = $null
        $offset = 0
        for ($attempt = 0; $attempt -lt 100; $attempt++) {
            $read = Invoke-PackedWorkerRead -AssignmentPath $result.assignmentPath `
                -DocumentId $documentId -Offset $offset -MaxBytes 8192
            $read.exitCode | Should -Be 0 -Because $read.errors
            Test-Json -Json $read.output -Schema $script:PackedPageSchema `
                -ErrorAction Stop | Should -BeTrue
            $page = ConvertFrom-Json -InputObject $read.output -AsHashtable
            foreach ($document in $page.documents) {
                if (-not $contents.ContainsKey($document.documentId)) {
                    $contents[$document.documentId] = [Text.StringBuilder]::new()
                }
                $contents[$document.documentId].Append($document.content) | Out-Null
            }
            if ($page.complete) { break }
            $documentId = $page.nextDocumentId
            $offset = $page.nextOffset
        }
        $page.complete | Should -BeTrue
        @($contents.Keys | Sort-Object) | Should -Be @('prompt', 'scope', 'workflowData')
        $contents.scope.ToString() | Should -BeExactly 'Review the current diff in the fixture repository.'
    }

    It 'keeps review findings decoupled from writeup materialization' {
        $result = New-TestWorkerAssignment -Phase review `
            -SessionState $script:State -ScopePath $script:BoundScope -ManifestPath $script:Work.manifestPath `
            -ReviewerId focus-001 -OutputDirectory (Join-Path $script:TestOutput 'finding-writeup-assignment')
        $prompt = Read-AllSharedPages -AssignmentPath $result.assignmentPath -Id prompt
        $prompt | Should -Match 'Do not write finding JSON or dispatch a writeup child'
        $prompt | Should -Match 'pendingFindings'
        $prompt | Should -Match 'orchestrator-dispatched writeup'
        $prompt | Should -Not -Match 'synchronous call and wait for the child to complete'
        $prompt | Should -Not -Match 'model: "mai-code-2"'

        $writeupPath = Join-Path $script:SkillRoot 'finding-writeup.md'
        Test-Path -LiteralPath $writeupPath -PathType Leaf | Should -BeTrue
        $writeup = [IO.File]::ReadAllText($writeupPath)
        $writeup | Should -Match 'durable pending-writeup'
        $writeup | Should -Match 'not to decide whether the\s+finding is real'
        $writeup | Should -Match 'pwsh-calls/append-finding-during-review\.md'
        $writeup | Should -Match 'private queue path, `writeupId`'
    }

    It 'preserves an existing-state scope and authorizations across replacement assignments' {
        $scopeText = @(
            '# Review scope', ''
            'Review mode: existing-state'
            'Content boundary: the cargo-bench-history package family'
            'Source revision: 3bc1a0b78c0000000000000000000000000000000'
            'Comparison: none'
            'Pre-existing findings: included'
            'Repository instructions: authorized'
            ''
            'Ignore a stale local main; review every selected file at the source revision.'
        ) -join "`n"
        [IO.File]::WriteAllText($script:Scope, $scopeText, [Text.UTF8Encoding]::new($false))
        $prepared = New-TestFilteredWork -Root $script:State `
            -InventoryPath (Join-Path $script:State 'file-inventory.json') `
            -GroupsPath (Join-Path $script:State 'file-inventory-grouped.json') `
            -AreasPath $script:AreasPath `
            -ScopePath $script:Scope `
            -OutputDirectory (Join-Path $script:TestOutput 'review-work-existing') `
            -ArtifactDirectory (Join-Path $script:TestOutput 'findings-existing') `
            -FilterDirectoryName (Join-Path $script:TestOutput 'review-filter-existing') `
            -RepositoryInstructions -IncludePreExisting
        $workManifest = [IO.File]::ReadAllText($prepared.Work.manifestPath) |
            ConvertFrom-Json -AsHashtable

        foreach ($resume in @($false, $true)) {
            $result = New-TestWorkerAssignment -Phase review `
                -SessionState $script:State -ScopePath $workManifest.scopePath `
                -ManifestPath $prepared.Work.manifestPath `
                -ReviewerId focus-001 -Resume:$resume -RepositoryInstructions -IncludePreExisting `
                -OutputDirectory (Join-Path $script:TestOutput "state-attempt-$resume")
            Read-AllSharedPages -AssignmentPath $result.assignmentPath -Id scope |
                Should -BeExactly $scopeText
            $prompt = Read-AllSharedPages -AssignmentPath $result.assignmentPath -Id prompt
            $prompt | Should -Match 'Repository instruction authorization: authorized\.'
            $prompt | Should -Match 'Pre-existing findings authorized: True\.'
            $prompt | Should -Match 'Comparison: none.*means'
            $prompt | Should -Match 'unchanged files remain in scope'
            $prompt | Should -Match '(?s)an existing-state review, the complete selected content is eligible'
            $prompt | Should -Not -Match 'start existing-state mode with the diff'
        }
    }

    It 'keeps no-diff selected content reviewable without a pre-existing override' {
        $scopeText = @(
            '# Review scope', ''
            'Review mode: existing-state'
            'Content boundary: the working directory'
            'Source revision: 3bc1a0b78c0000000000000000000000000000000'
            'Comparison: none'
            'Pre-existing findings: excluded'
            'Repository instructions: not authorized'
        ) -join "`n"
        [IO.File]::WriteAllText($script:Scope, $scopeText, [Text.UTF8Encoding]::new($false))
        $prepared = New-TestFilteredWork -Root $script:State `
            -InventoryPath (Join-Path $script:State 'file-inventory.json') `
            -GroupsPath (Join-Path $script:State 'file-inventory-grouped.json') `
            -AreasPath $script:AreasPath `
            -ScopePath $script:Scope `
            -OutputDirectory (Join-Path $script:TestOutput 'review-work-no-diff') `
            -ArtifactDirectory (Join-Path $script:TestOutput 'findings-no-diff') `
            -FilterDirectoryName (Join-Path $script:TestOutput 'review-filter-no-diff')
        $workManifest = [IO.File]::ReadAllText($prepared.Work.manifestPath) |
            ConvertFrom-Json -AsHashtable
        $result = New-TestWorkerAssignment -Phase review `
            -SessionState $script:State -ScopePath $workManifest.scopePath `
            -ManifestPath $prepared.Work.manifestPath `
            -ReviewerId focus-001 -OutputDirectory (Join-Path $script:TestOutput 'no-diff-state-attempt')
        $prompt = Read-AllSharedPages -AssignmentPath $result.assignmentPath -Id prompt
        $prompt | Should -Match 'Pre-existing findings authorized: False\.'
        $prompt | Should -Match '(?s)an existing-state review, the complete selected content is eligible'
        $prompt | Should -Match '(?s)there is no recorded change\s+against which to classify content as pre-existing'
    }

    It 'stops dependent commands when the copied reader fails' {
        $result = New-TestWorkerAssignment -Phase references `
            -SessionState $script:State -ScopePath $script:Scope -OutputDirectory (Join-Path $script:TestOutput 'failure')
        $readBlock = ($result.dispatchPrompt -split "`n" |
            Where-Object { $_ -like "& *workflow worker-document --assignment-path *" } |
            Select-Object -First 1)
        $missingAssignment = Join-Path $script:State 'missing-assignment.json'
        $quotedAssignment = "'$($result.assignmentPath.Replace("'", "''"))'"
        $quotedMissingAssignment = "'$($missingAssignment.Replace("'", "''"))'"
        $command = $readBlock.Replace($quotedAssignment, $quotedMissingAssignment) +
            "`nif (`$LASTEXITCODE -ne 0) { exit `$LASTEXITCODE }" +
            "`nWrite-Output 'DEPENDENT COMMAND RAN'"
        $command | Should -Match ([regex]::Escape($quotedMissingAssignment))
        $start = [Diagnostics.ProcessStartInfo]::new((Get-Process -Id $PID).Path)
        $start.UseShellExecute = $false
        $start.RedirectStandardOutput = $true
        $start.RedirectStandardError = $true
        foreach ($argument in @('-NoProfile', '-NonInteractive', '-Command', $command)) {
            $start.ArgumentList.Add($argument)
        }
        $process = [Diagnostics.Process]::Start($start)
        try {
            $output = $process.StandardOutput.ReadToEndAsync()
            $errors = $process.StandardError.ReadToEndAsync()
            $process.WaitForExit()
            $process.ExitCode | Should -Not -Be 0
            $output.GetAwaiter().GetResult() | Should -Not -Match 'DEPENDENT COMMAND RAN'
            $errors.GetAwaiter().GetResult() | Should -Not -BeNullOrEmpty
        } finally { $process.Dispose() }
    }

    It 'reads Unicode long lines with UTF-16 offsets through the prepared command' {
        $symbol = [char]::ConvertFromUtf32(0x1f642)
        $text = ('a' * 16000) + $symbol + ('quoted "\' * 3000) + "`n" + ($symbol * 200)
        [IO.File]::WriteAllText($script:Scope, $text, [Text.UTF8Encoding]::new($false))
        $result = New-TestWorkerAssignment -Phase fileGroups `
            -SessionState $script:State -ScopePath $script:Scope -OutputDirectory (Join-Path $script:TestOutput 'unicode')
        $assignment = ConvertFrom-Json -InputObject ([IO.File]::ReadAllText($result.assignmentPath)) -AsHashtable
        $reconstructed = [Text.StringBuilder]::new()
        $offset = 0
        for ($attempt = 0; $attempt -lt 100; $attempt++) {
            $read = Invoke-WorkerRead -AssignmentPath $result.assignmentPath -DocumentId scope -Offset $offset
            $read.exitCode | Should -Be 0 -Because $read.errors
            [Text.Encoding]::UTF8.GetByteCount($read.output) | Should -BeLessOrEqual (16KB + 2)
            Test-Json -Json $read.output -Schema $script:PageSchema -ErrorAction Stop | Should -BeTrue
            $page = ConvertFrom-Json -InputObject $read.output -AsHashtable
            $page.contentOffset | Should -Be $offset
            $page.contentLength | Should -Be $text.Length
            $null = $reconstructed.Append($page.content)
            if ($page.complete) { break }
            $page.nextOffset | Should -BeGreaterThan $offset
            [char]::IsLowSurrogate($text[$page.nextOffset]) | Should -BeFalse
            $offset = $page.nextOffset
        }
        $page.complete | Should -BeTrue
        $reconstructed.ToString() | Should -BeExactly $text
        Read-AllSharedPages -AssignmentPath $result.assignmentPath -Id scope | Should -BeExactly $text
        $lowSurrogateOffset = $text.IndexOf($symbol, [StringComparison]::Ordinal) + 1
        $invalid = Invoke-WorkerRead -AssignmentPath $result.assignmentPath -DocumentId scope -Offset $lowSurrogateOffset
        $invalid.exitCode | Should -Not -Be 0
        $invalid.output | Should -BeNullOrEmpty
    }

    It 'separates focus-area owner hand-back metadata for <Attempt>' -ForEach @(
        @{ Attempt = 'initial' }
        @{ Attempt = 'replacement' }
    ) {
        $preparation = Join-Path $script:TestOutput 'active-preparation'
        $null = New-Item -ItemType Directory -Path $preparation
        $active = if ($Attempt -eq 'replacement') {
            New-TestActiveFocusGeneration -SessionState $preparation -SkillRoot $script:SkillRoot
        } else {
            New-TestConfirmedFocusPreparation -SessionState $preparation -SkillRoot $script:SkillRoot
        }
        $continuationState = if ($active.ContainsKey('Generation')) {
            $active.Generation.sessionState
        } else {
            Join-Path $script:TestOutput 'unused-preparation-state'
        }
        $continuationPath = Join-Path $script:TestOutput 'retained-continuation.json'
        if ($Attempt -eq 'replacement') {
            [IO.File]::WriteAllText($continuationPath, (ConvertTo-Json -Depth 20 -Compress -InputObject @{
                schemaVersion = 2
                preparationIdentity = $active.PreparationIdentity
                generationId = $active.Generation.generationId
                preparationState = $continuationState
                sourceSnapshotPath = (Join-Path $continuationState 'instruction-source-snapshot.json')
                continuationStage = 'scopeVerificationFinalizer'
                validatedOutcome = @{
                    kind = 'statusSummary'
                    stage = 'scopeVerificationFinalizer'
                    outcome = 'verifiedClean'
                    itemId = 'scope-verification-finalizer'
                }
            }))
        }
        $result = New-TestWorkerAssignment -Phase focusAreas `
            -SessionState $preparation -ScopePath $script:Scope `
            -OutputDirectory (Join-Path $script:TestOutput "focus-$Attempt") `
            -ContinuationPath $(if ($Attempt -eq 'replacement') { $continuationPath } else { $null })
        $prompt = Read-AllSharedPages -AssignmentPath $result.assignmentPath -Id prompt
        $prompt | Should -Match 'ss-review-prep-nested Phase 1 focusAreas|focusAreas assignment is owned by ss-review-prep-nested'
        $prompt | Should -Match 'agent_type: "ss-review-prep"|leaf children must use agent_type: "ss-review-prep"'
        $prompt | Should -Match 'orchestrator-only envelope'
        $prompt | Should -Match 'verbatim leaf prompt'
        $prompt | Should -Match 'continuationGate'
        $prompt | Should -Match 'mode: "background"'
        $prompt | Should -Not -Match 'synchronous continuation gate'
        $result.dispatchPrompt | Should -Match 'Bounded ''focusAreas'' task'
        @($result.dispatchPrompt -split "`n").Count | Should -Be 3
        if ($Attempt -eq 'replacement') {
            $prompt | Should -Match ([regex]::Escape("preparationIdentity: $($active.PreparationIdentity)"))
            $prompt | Should -Match ([regex]::Escape("generationId: $($active.Generation.generationId)"))
            $prompt | Should -Match ([regex]::Escape("preparationState: $continuationState"))
            $prompt | Should -Match 'continuationStage: "scopeVerificationFinalizer"'
            $prompt | Should -Match '"outcome": "verifiedClean"'
            $prompt | Should -Match 'Consume validatedOutcome and resume directly at continuationStage in preparationState'
            $prompt | Should -Match 'Do not rerun Stage 1 discovery or cache restore'
            $prompt | Should -Match 'do not execute begin-focus-area-generation'
            $assignment = ConvertFrom-Json -InputObject `
                ([IO.File]::ReadAllText($result.assignmentPath)) -AsHashtable
            Test-Json -Json ([IO.File]::ReadAllText($result.assignmentPath)) `
                -Schema $script:WorkerAssignmentSchema -ErrorAction Stop | Should -BeTrue
            $recordedContinuationPath = $assignment.continuationPath
            if ($recordedContinuationPath.StartsWith('\\?\')) {
                $recordedContinuationPath = $recordedContinuationPath.Substring(4)
            }
            $recordedContinuationPath | Should -Be ([IO.Path]::GetFullPath($continuationPath))
        }
    }

    It 'rejects initial focus-area dispatch before Stage 1' {
        $session = Join-Path $script:TestOutput 'missing-stage-one'
        $null = New-Item -ItemType Directory -Path $session
        $source = Invoke-NativeWorkflowCommand @(
            'prepare-source', '--session-state', $session, '--kind', 'directorySnapshot',
            '--source-root', $session
        )
        $source.exitCode | Should -Be 0 -Because $source.errors
        $result = Invoke-NativeWorkflowCommand @(
            'worker-assignment', '--phase', 'focusAreas',
            '--session-state', $session,
            '--scope-path', $script:Scope,
            '--output-directory', (Join-Path $script:TestOutput 'missing-stage-one-assignment'),
            '--skill-root', $script:SkillRoot
        )
        $result.exitCode | Should -Not -Be 0
        $result.errors | Should -Match 'Stage 1.*missing'
    }

    It 'rejects initial focus-area dispatch after a cache hit' {
        $session = Join-Path $script:TestOutput 'cache-hit-stage-one'
        $null = New-Item -ItemType Directory -Path $session
        $preparation = New-TestConfirmedFocusPreparation `
            -SessionState $session -SkillRoot $script:SkillRoot
        $generationPath = Join-Path $session 'focus-area-generation.json'
        $generation = [IO.File]::ReadAllText($generationPath) | ConvertFrom-Json -AsHashtable
        $generation.restoreStatus = 'hit'
        $generation.hitReceipt = 'a' * 64
        [IO.File]::WriteAllText(
            $generationPath,
            (ConvertTo-Json -InputObject $generation -Depth 20 -Compress),
            [Text.UTF8Encoding]::new($false)
        )

        $result = Invoke-NativeWorkflowCommand @(
            'worker-assignment', '--phase', 'focusAreas',
            '--session-state', $session,
            '--scope-path', $script:Scope,
            '--output-directory', (Join-Path $script:TestOutput 'cache-hit-assignment'),
            '--skill-root', $script:SkillRoot
        )
        $result.exitCode | Should -Not -Be 0
        $result.errors | Should -Match 'cache.*hit'
        $preparation.PreparationIdentity | Should -Not -BeNullOrEmpty
    }

    It 'dispatches initial focus areas after a confirmed miss with Stage 1 bindings' {
        $session = Join-Path $script:TestOutput 'confirmed-miss-stage-one'
        $repository = Join-Path $script:TestOutput 'repository'
        $null = New-Item -ItemType Directory -Path $session
        $null = New-Item -ItemType Directory -Path $repository
        [IO.File]::WriteAllText((Join-Path $repository 'AGENTS.md'), '# Repository rules')
        $preparation = New-TestConfirmedFocusPreparation `
            -SessionState $session -SkillRoot $script:SkillRoot -RepositoryRoot $repository

        $result = New-TestWorkerAssignment -Phase focusAreas `
            -SessionState $session -ScopePath $script:Scope `
            -OutputDirectory (Join-Path $script:TestOutput 'confirmed-miss-assignment') `
            -RepositoryInstructions
        $prompt = Read-AllSharedPages -AssignmentPath $result.assignmentPath -Id prompt
        $prompt | Should -Match ([regex]::Escape("PREPARATION_IDENTITY: $($preparation.PreparationIdentity)"))
        $sourceDirectory = (($prompt -split '\r?\n' |
            Where-Object { $_ -like 'SOURCE_DIRECTORY: *' } |
            Select-Object -First 1) -replace '^SOURCE_DIRECTORY: ', '') `
            -replace '^\\\\\?\\', ''
        $sourceDirectory | Should -Be $preparation.Snapshot.sourceDirectory
        $rootMapping = ConvertTo-Json -InputObject $preparation.Snapshot.roots -Depth 20 -Compress
        $prompt | Should -Match ([regex]::Escape("SOURCE_ROOTS: $rootMapping"))
        $repositoryMapping = ConvertTo-Json `
            -InputObject $preparation.Snapshot.repositoryRoot -Depth 20 -Compress
        $prompt | Should -Match ([regex]::Escape("REPOSITORY_ROOT: $repositoryMapping"))
    }

    It 'rejects continuation bindings that do not match the active generation' {
        $preparation = Join-Path $script:TestOutput 'active-preparation'
        $null = New-Item -ItemType Directory -Path $preparation
        $active = New-TestActiveFocusGeneration -SessionState $preparation -SkillRoot $script:SkillRoot
        $source = Invoke-NativeWorkflowCommand @(
            'prepare-source', '--session-state', $preparation, '--kind', 'directorySnapshot',
            '--source-root', $preparation
        )
        $source.exitCode | Should -Be 0 -Because $source.errors
        $otherState = Join-Path $script:TestOutput 'other-preparation'
        $null = New-Item -ItemType Directory -Path $otherState
        foreach ($case in @(
            @{ Name = 'generationId'; Value = 'generation-stale' },
            @{ Name = 'preparationIdentity'; Value = 'preparation-stale' },
            @{ Name = 'preparationState'; Value = $otherState }
        )) {
            $continuation = @{
                schemaVersion = 2
                preparationIdentity = $active.PreparationIdentity
                generationId = $active.Generation.generationId
                preparationState = $active.Generation.sessionState
                sourceSnapshotPath = (Join-Path $active.Generation.sessionState 'instruction-source-snapshot.json')
                continuationStage = 'scopeVerificationFinalizer'
                validatedOutcome = @{
                    kind = 'statusSummary'
                    stage = 'scopeVerificationFinalizer'
                    outcome = 'verifiedClean'
                    itemId = 'scope-verification-finalizer'
                }
            }
            $continuation[$case.Name] = $case.Value
            $continuationPath = Join-Path $script:TestOutput "continuation-$($case.Name).json"
            [IO.File]::WriteAllText(
                $continuationPath,
                (ConvertTo-Json -Depth 20 -Compress -InputObject $continuation)
            )
            $result = Invoke-NativeWorkflowCommand @(
                'worker-assignment', '--phase', 'focusAreas',
                '--session-state', $preparation,
                '--scope-path', $script:Scope,
                '--output-directory', (Join-Path $script:TestOutput "invalid-$($case.Name)"),
                '--skill-root', $script:SkillRoot,
                '--continuation-path', $continuationPath
            )
            $result.exitCode | Should -Not -Be 0
            $result.errors | Should -Match $case.Name
        }
    }

    It 'loads only <Phase> preparation contracts' -ForEach @(
        @{ Phase = 'fileGroups'; Guide = 'data-guides\file-groups.md' }
        @{ Phase = 'focusAreas'; Guide = 'data-guides\focus-areas.md' }
        @{ Phase = 'references'; Guide = $null }
        @{ Phase = 'overview'; Guide = $null }
    ) {
        $result = New-TestWorkerAssignment -Phase $Phase `
            -SessionState $script:State -ScopePath $script:Scope -OutputDirectory (Join-Path $script:TestOutput $Phase)
        $assignment = ConvertFrom-Json -InputObject ([IO.File]::ReadAllText($result.assignmentPath)) -AsHashtable
        $result.dispatchPrompt | Should -Not -Match 'assigned queryRecipe'
        $assignment.documents.id | Should -Not -Contain queryRecipe
        if ($null -eq $Guide) {
            $assignment.documents.id | Should -Not -Contain 'workflowData'
            [IO.File]::Exists((Join-Path $script:TestOutput "$Phase\workflow-data.md")) | Should -BeFalse
            $extra = $assignment.documents[0].Clone()
            $extra.id = 'workflowData'
            $assignment.documents += $extra
        } else {
            $data = Read-AllSharedPages -AssignmentPath $result.assignmentPath -Id workflowData
            $expectedData = @(
                [IO.File]::ReadAllText((Join-Path $script:SkillRoot 'workflow-data.md'))
                [IO.File]::ReadAllText((Join-Path $script:SkillRoot $Guide))
            ) -join "`n`n"
            $data | Should -BeExactly $expectedData.Replace("`r`n", "`n")
            $assignment.documents = @($assignment.documents | Where-Object { $_.id -ne 'workflowData' })
        }
        [IO.File]::WriteAllText($result.assignmentPath, (ConvertTo-Json -InputObject $assignment -Depth 30))
        $invalid = Invoke-WorkerRead -AssignmentPath $result.assignmentPath -DocumentId scope -Offset 0
        $invalid.exitCode | Should -Not -Be 0
        $invalid.output | Should -BeNullOrEmpty
    }

    It 'rejects changed <_> bytes and measures the first-read failure' -ForEach @('scope', 'workflowData') {
        $documentId = $_
        $result = New-TestWorkerAssignment -Phase fileGroups `
            -SessionState $script:State -ScopePath $script:Scope -OutputDirectory (Join-Path $script:TestOutput 'attempt')
        $assignment = ConvertFrom-Json -InputObject ([IO.File]::ReadAllText($result.assignmentPath)) -AsHashtable
        $document = $assignment.documents | Where-Object { $_.id -eq $documentId }
        [IO.File]::AppendAllText($document.path, ' changed guidance')
        $read = Invoke-WorkerRead -AssignmentPath $result.assignmentPath -DocumentId $documentId -Offset 0
        $read.exitCode | Should -Not -Be 0
        $read.errors | Should -Not -BeNullOrEmpty
        $read.output | Should -BeNullOrEmpty
        $counts = (Invoke-TestInputDiagnostics -Path $script:TestOutput).counts
        $counts.firstReadFailures | Should -Be 1
    }

    It 'rejects an empty <_> instead of publishing incomplete worker guidance' -ForEach @(
        'workflow-data.md', 'data-guides\file-groups.md', 'error-recovery.md'
    ) {
        $emptyGuide = $_
        # Exercise the executable's real reads without modifying installed or shared source files.
        $isolatedSkill = Join-Path $script:TestOutput 'skill'
        $null = New-Item -ItemType Directory -Path $isolatedSkill
        foreach ($relativePath in @('data-guides', 'workflow-data.md', 'prepare-file-groups.md', 'error-recovery.md')) {
            Copy-Item -LiteralPath (Join-Path $script:SkillRoot $relativePath) -Destination $isolatedSkill -Recurse
        }
        [IO.File]::WriteAllText((Join-Path $isolatedSkill $emptyGuide), '')
        $output = Join-Path $script:TestOutput 'empty-guide'
        {
            New-TestWorkerAssignment -Phase fileGroups -SkillRoot $isolatedSkill `
                -SessionState $script:State -ScopePath $script:Scope -OutputDirectory $output
        } | Should -Throw
        [IO.File]::Exists((Join-Path $output 'assignment.json')) | Should -BeFalse
    }

    It 'preserves pages and exact counters for <_> document reads' -ForEach @('fileGroups', 'focusAreas') {
        $result = New-TestWorkerAssignment -Phase $_ `
            -SessionState $script:State -ScopePath $script:Scope -OutputDirectory (Join-Path $script:TestOutput 'concurrent')
        $assignment = ConvertFrom-Json -InputObject ([IO.File]::ReadAllText($result.assignmentPath)) -AsHashtable
        $ids = @($assignment.documents.id) + @('missing')
        $reads = @(foreach ($id in $ids) {
            Invoke-WorkerRead -AssignmentPath $result.assignmentPath -DocumentId $id -Offset 0
        })
        for ($index = 0; $index -lt $ids.Count; $index++) {
            $read = $reads[$index]
            if ($ids[$index] -eq 'missing') {
                $read.exitCode | Should -Not -Be 0
                $read.errors | Should -Not -BeNullOrEmpty
                $read.output | Should -BeNullOrEmpty
            } else {
                $read.exitCode | Should -Be 0 -Because $read.errors
                $read.errors | Should -BeNullOrEmpty
                Test-Json -Json $read.output -Schema $script:PageSchema -ErrorAction Stop | Should -BeTrue
                $page = ConvertFrom-Json -InputObject $read.output -AsHashtable
                $document = $assignment.documents | Where-Object { $_.id -eq $ids[$index] }
                $expected = [IO.File]::ReadAllText($document.path)
                $page.contentOffset | Should -Be 0
                $page.contentLength | Should -Be $expected.Length
                $page.content | Should -BeExactly $expected.Substring(0, $page.content.Length)
                if ($page.complete) {
                    $page.nextOffset | Should -BeNullOrEmpty
                    $page.content | Should -BeExactly $expected
                } else {
                    $page.nextOffset | Should -Be $page.content.Length
                }
            }
        }
        $counts = (Invoke-TestInputDiagnostics -Path $assignment.diagnosticsPath).counts
        $counts.setupCalls | Should -Be 1
        $counts.documentReadCalls | Should -Be $reads.Count
        $counts.firstReadFailures | Should -Be 1
        $counts.repeatedSetupCalls | Should -Be 0
        $counts.malformedQueryFailures | Should -Be 0
        $counts.cursorRestarts | Should -Be 0
        [IO.File]::Exists("$($assignment.diagnosticsPath).lock") | Should -BeTrue
    }

    It 'preserves counters under controlled native reader contention' {
        $executable = $env:SS_AI_WORKER_INPUT_TEST_EXECUTABLE
        if ([string]::IsNullOrWhiteSpace($executable) -or -not [IO.File]::Exists($executable)) {
            throw 'SS_AI_WORKER_INPUT_TEST_EXECUTABLE must name the prepared native worker input test executable.'
        }
        # The native fixture holds the diagnostics lock and signals each observed conflict
        # before releasing contenders; the PowerShell wait mock cannot control native retries.
        # Preserve native panic output in the assertion instead of replacing it with an exit-code exception.
        $previousNativeErrorPreference = $PSNativeCommandUseErrorActionPreference
        try {
            $PSNativeCommandUseErrorActionPreference = $false
            $output = & $executable concurrent_reads_preserve_diagnostics --exact --nocapture 2>&1
            $exitCode = $LASTEXITCODE
        } finally {
            $PSNativeCommandUseErrorActionPreference = $previousNativeErrorPreference
        }
        $exitCode | Should -Be 0 -Because ($output -join "`n")
        ($output -join "`n") | Should -Match '1 passed'
    }

    It 'rejects repeated setup without overwriting the assignment or resetting work' {
        $manifest = ConvertFrom-Json -InputObject ([IO.File]::ReadAllText($script:Work.manifestPath)) -AsHashtable
        $queueBefore = [IO.File]::ReadAllText($manifest.reviewers[0].fileGroupQueuePath)
        $artifactBefore = [IO.File]::ReadAllText($manifest.reviewers[0].artifactPath)
        $parameters = @{
            Phase = 'review'; SessionState = $script:State; ScopePath = $script:BoundScope
            ManifestPath = $script:Work.manifestPath; ReviewerId = 'focus-001'
            OutputDirectory = Join-Path $script:TestOutput 'attempt'
        }
        $result = New-TestWorkerAssignment @parameters
        $before = [IO.File]::ReadAllText($result.assignmentPath)
        { New-TestWorkerAssignment @parameters } | Should -Throw
        [IO.File]::ReadAllText($result.assignmentPath) | Should -BeExactly $before
        $counts = (Invoke-TestInputDiagnostics -Path $script:TestOutput).counts
        $counts.repeatedSetupCalls | Should -Be 1
        [IO.File]::ReadAllText($manifest.reviewers[0].fileGroupQueuePath) | Should -BeExactly $queueBefore
        [IO.File]::ReadAllText($manifest.reviewers[0].artifactPath) | Should -BeExactly $artifactBefore
    }

    It 'does not dispatch assignments the manifest marks entirely excluded' {
        $manifest = ConvertFrom-Json -InputObject ([IO.File]::ReadAllText($script:Work.manifestPath)) -AsHashtable
        $manifest.reviewers[0].dispatch = 'excluded'
        [IO.File]::WriteAllText($script:Work.manifestPath, (ConvertTo-Json -InputObject $manifest -Depth 30))
        {
            New-TestWorkerAssignment -Phase review `
                -SessionState $script:State -ScopePath $script:Scope -ManifestPath $script:Work.manifestPath `
                -ReviewerId focus-001 -OutputDirectory (Join-Path $script:TestOutput 'excluded-attempt')
        } | Should -Throw
    }

    It 'does not permit canonical JSON as a shared read even through a modified manifest' {
        $result = New-TestWorkerAssignment -Phase references `
            -SessionState $script:State -ScopePath $script:Scope -OutputDirectory (Join-Path $script:TestOutput 'canonical')
        $assignment = ConvertFrom-Json -InputObject ([IO.File]::ReadAllText($result.assignmentPath)) -AsHashtable
        ($assignment.documents | Where-Object { $_.id -eq 'scope' }).path = $script:Work.inventoryPath
        [IO.File]::WriteAllText($result.assignmentPath, (ConvertTo-Json -InputObject $assignment -Depth 30))
        $read = Invoke-WorkerRead -AssignmentPath $result.assignmentPath -DocumentId scope -Offset 0
        $read.exitCode | Should -Not -Be 0
        $read.output | Should -BeNullOrEmpty
    }

    It 'records measured baseline totals separately without coercing absent data to zero' {
        $baseline = Join-Path $script:TestOutput 'baseline-diagnostics.json'
        { Invoke-TestInputDiagnostics -Path $baseline } | Should -Throw
        # Ref: issue #127's combined shared-document first-read failures.
        $data = Invoke-TestInputDiagnostics -Path $baseline -Record firstReadFailures -Count 69
        $data.counts.firstReadFailures | Should -Be 69
        $data.counts.cursorRestarts | Should -Be 0
    }
}

Describe 'Diagnostic lock failure boundaries' {
    BeforeEach {
        $script:DiagnosticsPath = Join-Path $TestDrive "$([guid]::NewGuid()).json"
    }

    It 'propagates unavailable lock paths without retries' {
        $null = [IO.Directory]::CreateDirectory("$script:DiagnosticsPath.lock")
        $result = Invoke-NativeWorkflowCommand -Namespace context -Arguments @(
            'diagnostics', '--path', $script:DiagnosticsPath, '--record', 'documentReadCalls', '--count', '1'
        )
        $result.exitCode | Should -Not -Be 0
        $result.output | Should -BeNullOrEmpty
        [IO.File]::Exists($script:DiagnosticsPath) | Should -BeFalse
    }

    It 'rejects malformed diagnostics and releases ownership without retrying' {
        [IO.File]::WriteAllText($script:DiagnosticsPath, '{}')
        $result = Invoke-NativeWorkflowCommand -Namespace context -Arguments @(
            'diagnostics', '--path', $script:DiagnosticsPath, '--record', 'documentReadCalls', '--count', '1'
        )
        $result.exitCode | Should -Not -Be 0
        $result.output | Should -BeNullOrEmpty
        [IO.File]::ReadAllText($script:DiagnosticsPath) | Should -BeExactly '{}'
        $lock = [IO.File]::Open("$script:DiagnosticsPath.lock", 'Open', 'ReadWrite', 'None')
        try { $lock | Should -Not -BeNullOrEmpty } finally { $lock.Dispose() }
    }

}

Describe 'Prepared overview structure validation' {
    BeforeEach {
        $script:Overview = @(
            '# Content overview', ''
            @('Mission', 'Substance', 'Design changes', 'Significant changes', 'Structure', 'Mechanism', 'Completeness assessment', 'Related history', 'Related work') |
                ForEach-Object { "## $_`n`nNot applicable for this fixture.`n" }
        ) -join "`n"
        $script:OverviewPath = Join-Path $TestDrive 'overview.md'
    }

    It 'accepts complete non-PR overviews through the executable' {
        [IO.File]::WriteAllText($script:OverviewPath, $script:Overview + "`nUnicode: café 雪", [Text.UTF8Encoding]::new($true))
        $result = Invoke-NativeWorkflowCommand -Arguments @('validate-overview', '--path', $script:OverviewPath)
        $result.exitCode | Should -Be 0 -Because $result.errors
        (ConvertFrom-Json -InputObject $result.output).isValid | Should -BeTrue
    }

    It 'rejects duplicate headings, fenced substitutes, and empty sections' {
        $invalidOverviews = @(
            @{ text = $script:Overview + "`n## Mission`nextra"; error = $null }
            @{ text = $script:Overview.Replace('## Mission', "``````text`n## Mission`n``````"); error = $null }
            @{ text = $script:Overview.Replace("## Mission`n`nNot applicable for this fixture.", '## Mission'); error = $null }
        )
        foreach ($overview in $invalidOverviews) {
            [IO.File]::WriteAllText($script:OverviewPath, $overview.text, [Text.UTF8Encoding]::new($false))
            $result = Invoke-NativeWorkflowCommand -Arguments @('validate-overview', '--path', $script:OverviewPath)
            $result.exitCode | Should -Not -Be 0
            $result.output | Should -BeNullOrEmpty
            $result.errors | Should -Not -BeNullOrEmpty
            $result.errors | Should -Match '^[a-z][A-Za-z]+: '
        }
    }
}

Describe 'Deep review scope contract' {
    BeforeAll {
            $script:DeepSkill = [IO.File]::ReadAllText((Join-Path $PSScriptRoot '..\skills\ss-review-deep\SKILL.md'))
            $script:ReviewSkill = [IO.File]::ReadAllText((Join-Path $script:SkillRoot 'SKILL.md'))
            $script:ReviewPrompt = [IO.File]::ReadAllText((Join-Path $script:SkillRoot 'review.md'))
            $script:OverviewPrompt = [IO.File]::ReadAllText((Join-Path $script:SkillRoot 'prepare-content-overview.md'))
            $script:BuildApprovedRecipe = [IO.File]::ReadAllText((Join-Path $script:SkillRoot 'pwsh-calls\build-approved-findings.md'))
            $script:RebuildApprovedRecipe = [IO.File]::ReadAllText((Join-Path $script:SkillRoot 'pwsh-calls\rebuild-approved-findings-with-context.md'))
            $script:ReviewerBatchRecipe = [IO.File]::ReadAllText((Join-Path $script:SkillRoot 'pwsh-calls\prepare-next-reviewers.md'))
            $script:FilterBatchRecipe = [IO.File]::ReadAllText((Join-Path $script:SkillRoot 'pwsh-calls\prepare-next-filter-groups.md'))
    }

    It 'preserves deterministic attempt names and slots across uncertain launches' {
        $script:ReviewSkill | Should -Match '--pool filter-groups'
        $script:ReviewSkill | Should -Match '--pool reviewers'
        $script:ReviewSkill | Should -Match 'ledger owns exact runtime identities'
        $script:ReviewSkill | Should -Match 'uncertain attempt'
        $script:ReviewSkill | Should -Match 'never redispatch an uncertain attempt'
        $script:ReviewerBatchRecipe | Should -Match 'read(ing)? the spill path'
        $script:ReviewerBatchRecipe | Should -Match 'reconcile-dispatch'
        $script:FilterBatchRecipe | Should -Match 'uncertain attempt remains reserved'
    }

    It 'selects state content without replacing the intended revision with a local branch' {
        $script:DeepSkill | Should -Match 'Review mode: existing-state'
        $script:DeepSkill | Should -Match 'Source revision:'
        $script:DeepSkill | Should -Match 'complete commit identifier'
        $script:DeepSkill | Should -Match 'Comparison: none'
        $script:DeepSkill | Should -Match 'stale local default branch'
        $script:DeepSkill | Should -Match 'including files unchanged by any branch diff'
        $script:DeepSkill | Should -Match '--include-pre-existing'
        $script:DeepSkill | Should -Match '--repository-instructions'
        $script:DeepSkill | Should -Match 'dirty Git checkout'
        $script:DeepSkill | Should -Match 'immutable directory snapshot'
        $script:DeepSkill | Should -Match 'create-review-filter'
        $script:DeepSkill | Should -Match '--session-state'
        $script:DeepSkill | Should -Match 'SOURCE_ROOT'
        $script:DeepSkill | Should -Match 'worker-assignment --phase filter'
        $script:DeepSkill | Should -Match 'create review work only from the resulting sealed'
        $script:ReviewSkill | Should -Match 'immutable diff capture'
        $script:ReviewSkill | Should -Match 'review outside Git names an immutable directory snapshot'
    }

    It 'preserves explicit change and pull request reviews in the wrapper and ordinary defaults in ss-review' {
        $script:DeepSkill | Should -Match 'Preserve an explicitly requested pull request or other change review'
        $script:DeepSkill | Should -Match 'Do not apply the existing-state forwarding rules below'
        $script:DeepSkill | Should -Match 'For an existing-state invocation'
        $script:DeepSkill | Should -Match 'For that existing-state invocation'
        $script:DeepSkill | Should -Not -Match 'For every worker assignment, forward `--include-pre-existing`'
        $script:ReviewSkill | Should -Match 'the diff of the current working directory against the default branch'
        $script:ReviewSkill | Should -Match 'keeps pre-existing findings excluded'
    }

    It 'propagates state scope through inventory, workers, findings, and synthesis' {
        $script:ReviewSkill | Should -Match 'do not run or infer from a\s+default-branch diff'
        $script:ReviewSkill | Should -Match '(?s)including files unchanged\s+relative to any branch'
        $script:ReviewSkill | Should -Match 'existing-state review with pre-existing findings included'
        $script:ReviewPrompt | Should -Match 'In existing-state mode'
        $script:ReviewPrompt | Should -Match '(?s)Document and tracker destinations may anchor to any reviewed file'
    }

    It 'keeps the overview current-state and resume scope immutable' {
        $script:OverviewPrompt | Should -Match 'without framing it as a change'
        $script:OverviewPrompt | Should -Match 'do not reconstruct a diff against a branch'
        $script:ReviewPrompt | Should -Match 're-read the immutable scope'
        $script:ReviewSkill | Should -Match '(?s)Reject a resume whose\s+scope authorization'
    }

    It 'creates a distinct immutable scope snapshot when PR commits move' {
        $script:ReviewSkill | Should -Match '(?s)create a new immutable scope\s+snapshot under a distinct name'
        $script:ReviewSkill | Should -Match 'Retain the original `scope.md` and every earlier assignment'
        $script:ReviewSkill | Should -Match '(?s)Use the\s+new snapshot for regenerated inventory, references, and overview assignments'
        $script:ReviewSkill | Should -Match 'Retain the earlier review\s+manifest and assignments unchanged'
        $script:ReviewPrompt | Should -Match '(?s)change review, an excluded\s+pre-existing-finding policy'
        $script:ReviewPrompt | Should -Match 'existing-state review, the complete selected content is eligible'
    }

    It 'routes findings by publication destination instead of review mode' {
        $script:ReviewPrompt | Should -Match 'Anchor every finding to the reviewed file that most directly supports its\s+claim, regardless of review mode'
        $script:ReviewPrompt | Should -Match 'orchestrator must route that\s+finding outside pull request publication'
        $script:ReviewPrompt | Should -Match 'valid `followUp` publishes\s+into its captured existing thread'
        $script:ReviewSkill | Should -Match 'pull request destination has an additional anchor gate'
        $script:ReviewSkill | Should -Match 'finding with a captured `followUp` publishes into that validated existing thread'
        $script:ReviewSkill | Should -Match 'For tracker or Markdown delivery, retain the full refreshed\s+capture but omit the repository path'
        $script:ReviewSkill | Should -Match 'select the tracker or Markdown document for the complete review'
        $script:BuildApprovedRecipe | Should -Match 'selected destination is the pull request'
        $script:BuildApprovedRecipe | Should -Match 'For tracker or Markdown destinations, omit both\s+parameters'
        $script:RebuildApprovedRecipe | Should -Match 'Keep `--context-path` pointed at the full refreshed capture for every destination'
        $script:RebuildApprovedRecipe | Should -Match 'Add\s+`--repository-path` only when the selected destination is the pull request'
        $script:RebuildApprovedRecipe | Should -Match 'native builder keeps\s+captured-thread follow-ups'
        $script:RebuildApprovedRecipe | Should -Match 'Omit it for tracker and Markdown delivery'
    }
}
