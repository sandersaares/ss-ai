#Requires -Version 7.6

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $true

BeforeAll {
    $script:SkillRoot = Join-Path (Split-Path -Parent $PSScriptRoot) 'skills\ss-review'
    . (Join-Path (Split-Path -Parent $PSScriptRoot) 'evals\ss-review\fixtures\e2e\lib\SelfReviewEvidence.ps1')

    function Invoke-WorkCommand {
        param([string[]] $ArgumentList)
        $executable = Get-Command ss-ai -CommandType Application | Select-Object -First 1
        $start = [Diagnostics.ProcessStartInfo]::new($executable.Source)
        foreach ($argument in (@('workflow') + $ArgumentList)) {
            $start.ArgumentList.Add($argument)
        }
        $start.UseShellExecute = $false
        $start.RedirectStandardOutput = $true
        $start.RedirectStandardError = $true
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
        } finally {
            $process.Dispose()
        }
    }
    function Invoke-WorkJson {
        param([string[]] $ArgumentList)
        $result = Invoke-WorkCommand -ArgumentList $ArgumentList
        $result.exitCode | Should -Be 0 -Because $result.errors
        $result.errors | Should -BeNullOrEmpty
        $result.output | ConvertFrom-Json
    }

    function Write-WorkJson {
        param([string] $Path, $Value)
        [IO.File]::WriteAllText($Path, (ConvertTo-Json -InputObject $Value -Depth 30))
    }

    function New-FilteredReviewWork {
        param(
            [string] $Root, [string] $Inventory, [string] $Groups, [string] $Areas,
            [string] $OutputDirectory, [string] $ArtifactDirectory,
            [int] $MaxGroupsPerReviewer = 2, [switch] $OmitMaxGroupsPerReviewer,
            [switch] $Seal, [switch] $AllExcluded
        )
        $scope = Join-Path $Root 'scope.md'
        $overview = Join-Path $Root 'content-overview.md'
        [IO.File]::WriteAllText($scope, 'Review mode: change')
        [IO.File]::WriteAllText($overview, 'The selected files form one review scope.')
        Invoke-WorkJson -ArgumentList @(
            'prepare-source', '--session-state', $Root, '--kind', 'directorySnapshot',
            '--source-root', $Root
        ) | Out-Null
        $filterDirectory = Join-Path $Root 'review-filter'
        $created = Invoke-WorkJson -ArgumentList @(
            'create-review-filter', '--scope-path', $scope, '--overview-path', $overview,
            '--inventory-path', $Inventory, '--file-groups-path', $Groups,
            '--focus-area-directory', $Areas, '--repository-root', $Root,
            '--output-directory', $filterDirectory, '--session-state', $Root
        )
        $manifest = Get-Content -LiteralPath $created.manifestPath -Raw | ConvertFrom-Json
        if (-not $Seal) {
            return @{ filter = $created; manifest = $manifest }
        }
        while ($true) {
            $claim = Invoke-WorkJson -ArgumentList @('next-review-item', '--queue-path', $created.queuePath)
            if ($claim.exhausted) { break }
            $attempt = Join-Path $filterDirectory "attempt-$($claim.item.groupId)"
            $assignment = Invoke-WorkJson -ArgumentList @(
                'worker-assignment', '--phase', 'filter', '--session-state', $Root,
                '--scope-path', $manifest.scopePath, '--output-directory', $attempt,
                '--skill-root', $script:SkillRoot, '--filter-manifest-path', $created.manifestPath,
                '--group-id', $claim.item.groupId
            )
            Invoke-WorkJson -ArgumentList @(
                'bind-dispatch', '--pool', 'filter-groups',
                '--manifest-path', $created.manifestPath,
                '--batch-id', $assignment.claimBatchId,
                '--receipt-sha256', $assignment.receiptSha256,
                '--attempt-key', $assignment.attemptName,
                '--agent-id', "agent-$($assignment.attemptName)",
                '--runtime-name', $assignment.attemptName
            ) | Out-Null
            $draftPath = Join-Path $attempt 'decision.json'
            Write-WorkJson -Path $draftPath -Value @{
                schemaVersion = 2
                groupId = $claim.item.groupId
                inspectedFileContents = $false
                decisions = @($manifest.focusAreas | ForEach-Object {
                    @{
                        focusAreaId = $_.focusAreaId
                        relevant = -not $AllExcluded
                        reason = 'The complete catalog remains plausibly applicable.'
                    }
                })
            }
            Invoke-WorkJson -ArgumentList @(
                'record-filter-decision', '--manifest-path', $created.manifestPath,
                '--assignment-path', $assignment.assignmentPath, '--decision-path', $draftPath
            ) | Out-Null
            Invoke-WorkJson -ArgumentList @(
                'resolve-dispatch', '--pool', 'filter-groups',
                '--manifest-path', $created.manifestPath,
                '--attempt-key', $assignment.attemptName,
                '--outcome', 'completed',
                '--agent-id', "agent-$($assignment.attemptName)"
            ) | Out-Null
        }
        $sealed = Invoke-WorkJson -ArgumentList @(
            'validate-review-filter', '--manifest-path', $created.manifestPath, '--seal'
        )
        $sealed.isValid | Should -BeTrue
        $workArguments = @(
            'create-review-work', '--filter-manifest-path', $created.manifestPath,
            '--artifact-directory', $ArtifactDirectory, '--output-directory', $OutputDirectory
        )
        if (-not $OmitMaxGroupsPerReviewer) {
            $workArguments += @('--max-groups-per-reviewer', "$MaxGroupsPerReviewer")
        }
        $work = Invoke-WorkJson -ArgumentList $workArguments
        @{ filter = $created; manifest = $manifest; sealed = $sealed; work = $work }
    }
}

Describe 'Native review work CLI' {
    BeforeEach {
        $script:AlternatePaths = $false
        $script:Root = Join-Path $TestDrive ([guid]::NewGuid())
        $script:Areas = Join-Path $script:Root 'fixture-focus-areas'
        [void] [IO.Directory]::CreateDirectory($script:Areas)
        Invoke-WorkJson -ArgumentList @(
            'prepare-source', '--session-state', $script:Root, '--kind', 'directorySnapshot',
            '--source-root', $script:Root
        ) | Out-Null
        [IO.File]::WriteAllText((Join-Path $script:Areas 'area.md'), 'Review correctness.')
        $script:Files = @(
            @{ path = Join-Path $script:Root 'new [file].rs'; sizeBytes = 1; change = 'new' }
            @{ path = Join-Path $script:Root 'deleted.rs'; sizeBytes = 3; change = 'deleted' }
        )
        $script:Groups = @(
            @{ groupId = 'group-001'; files = @($script:Files[0]) }
            @{ groupId = 'group-002'; files = @($script:Files[1]) }
        )
        $script:Inventory = Join-Path $script:Root 'inventory.json'
        $script:GroupedInventory = Join-Path $script:Root 'groups.json'
        Write-WorkJson -Path $script:Inventory -Value $script:Files
        Write-WorkJson -Path $script:GroupedInventory -Value $script:Groups
        $script:Work = Join-Path $script:Root 'work'
        $script:Findings = Join-Path $script:Root 'findings'
        [IO.File]::WriteAllText((Join-Path $script:Root 'scope.md'), 'Review mode: change')
        [IO.File]::WriteAllText((Join-Path $script:Root 'overview.md'), 'Review the fixture.')
    }

    It 'requires a sealed filter handoff before review work' {
        $state = New-FilteredReviewWork -Root $script:Root -Inventory $script:Inventory `
            -Groups $script:GroupedInventory -Areas $script:Areas -OutputDirectory $script:Work `
            -ArtifactDirectory $script:Findings
        $result = Invoke-WorkCommand -ArgumentList @(
            'create-review-work', '--filter-manifest-path', $state.filter.manifestPath,
            '--artifact-directory', $script:Findings, '--output-directory', $script:Work
        )
        $result.exitCode | Should -Not -Be 0
        $result.output | Should -BeNullOrEmpty
        $result.errors | Should -Match '^io: |^invalidInput: '
        Test-Path -LiteralPath $script:Work | Should -BeFalse
    }

    It 'reports an omitted deleted path without creating review work' {
        Write-WorkJson -Path $script:GroupedInventory -Value @($script:Groups[0])
        $result = Invoke-WorkCommand -ArgumentList @(
            'create-review-filter', '--scope-path', (Join-Path $script:Root 'scope.md'),
            '--overview-path', (Join-Path $script:Root 'overview.md'),
            '--inventory-path', $script:Inventory, '--file-groups-path', $script:GroupedInventory,
            '--focus-area-directory', $script:Areas, '--repository-root', $script:Root,
            '--output-directory', (Join-Path $script:Root 'review-filter'),
            '--session-state', $script:Root
        )
        $result.exitCode | Should -Not -Be 0
        $result.output | Should -BeNullOrEmpty
        $result.errors | Should -Match '^invalidInput: '
        Test-Path -LiteralPath $script:Work | Should -BeFalse
    }

    It 'shards pending groups across private reviewers with the configured group cap' {
        $files = @(1..5 | ForEach-Object {
            @{ path = Join-Path $script:Root "source-$_.rs"; sizeBytes = 1; change = 'modified' }
        })
        $groups = @(1..5 | ForEach-Object {
            @{ groupId = "group-00$_"; files = @($files[$_ - 1]) }
        })
        Write-WorkJson -Path $script:Inventory -Value $files
        Write-WorkJson -Path $script:GroupedInventory -Value $groups

        $work = (New-FilteredReviewWork -Root $script:Root -Inventory $script:Inventory `
            -Groups $script:GroupedInventory -Areas $script:Areas -OutputDirectory $script:Work `
            -ArtifactDirectory $script:Findings -MaxGroupsPerReviewer 2 -Seal).work
        $work.reviewerCount | Should -Be 3
        $work.dispatchCount | Should -Be 3
        $manifest = Get-Content -LiteralPath $work.manifestPath -Raw | ConvertFrom-Json
        $manifest.schemaVersion | Should -Be 4
        $schema = Get-Content -LiteralPath (
            Join-Path $script:SkillRoot 'schemas\workflow-data.schema.json'
        ) -Raw | ConvertFrom-Json -AsHashtable
        $schema['$ref'] = '#/$defs/reviewWork'
        Test-Json -Json (Get-Content -LiteralPath $work.manifestPath -Raw) `
            -Schema (ConvertTo-Json -InputObject $schema -Depth 100 -Compress) |
            Should -BeTrue
        @($manifest.reviewers.reviewerId) | Should -Be @('focus-001-p01', 'focus-001-p02', 'focus-001-p03')
        @($manifest.reviewers.shardIndex) | Should -Be @(1, 2, 3)
        @($manifest.reviewers.shardCount) | Should -Be @(3, 3, 3)
        @($manifest.reviewers.focusAreaId | Select-Object -Unique) | Should -Be @('focus-001')
        @($manifest.reviewers | ForEach-Object { @($_.assignedGroupIds).Count }) | Should -Be @(2, 2, 1)
        @($manifest.reviewers.assignedGroupIds | Sort-Object) | Should -Be @(
            'group-001', 'group-002', 'group-003', 'group-004', 'group-005'
        )
        foreach ($reviewer in $manifest.reviewers) {
            $journal = Get-Content -LiteralPath $reviewer.fileGroupQueuePath -Raw | ConvertFrom-Json
            $journal.schemaVersion | Should -Be 7
            @($journal.assignedGroupIds) | Should -Be @($reviewer.assignedGroupIds)
            @($journal.items.groupId) | Should -Be @($reviewer.assignedGroupIds)
        }
    }

    It 'uses two pending groups per shard when the group cap is omitted' {
        $files = @(1..3 | ForEach-Object {
            @{ path = Join-Path $script:Root "default-source-$_.rs"; sizeBytes = 1; change = 'modified' }
        })
        $groups = @(1..3 | ForEach-Object {
            @{ groupId = "group-00$_"; files = @($files[$_ - 1]) }
        })
        Write-WorkJson -Path $script:Inventory -Value $files
        Write-WorkJson -Path $script:GroupedInventory -Value $groups

        $work = (New-FilteredReviewWork -Root $script:Root -Inventory $script:Inventory `
            -Groups $script:GroupedInventory -Areas $script:Areas -OutputDirectory $script:Work `
            -ArtifactDirectory $script:Findings -OmitMaxGroupsPerReviewer -Seal).work
        $work.maxGroupsPerReviewer | Should -Be 2
        $manifest = Get-Content -LiteralPath $work.manifestPath -Raw | ConvertFrom-Json
        @($manifest.reviewers.reviewerId) | Should -Be @('focus-001-p01', 'focus-001-p02')
        @($manifest.reviewers[0].assignedGroupIds) | Should -Be @('group-001', 'group-002')
        @($manifest.reviewers[1].assignedGroupIds) | Should -Be @('group-003')
    }

    It 'validates an all-pruned review without dispatching workers' {
        $state = New-FilteredReviewWork -Root $script:Root -Inventory $script:Inventory `
            -Groups $script:GroupedInventory -Areas $script:Areas -OutputDirectory $script:Work `
            -ArtifactDirectory $script:Findings -Seal -AllExcluded
        $state.work.dispatchCount | Should -Be 0
        $state.work.excludedReviewerCount | Should -Be 1
        $queue = Get-Content -LiteralPath $state.work.focusAreaQueuePath -Raw | ConvertFrom-Json
        $queue.schemaVersion | Should -Be 2
        @($queue.claimed) | Should -BeNullOrEmpty
        @($queue.items) | Should -BeNullOrEmpty
        $manifest = Get-Content -LiteralPath $state.work.manifestPath -Raw | ConvertFrom-Json
        $manifest.reviewers[0].dispatch | Should -BeExactly 'excluded'
        $artifact = Get-Content -LiteralPath $manifest.reviewers[0].artifactPath -Raw | ConvertFrom-Json
        $artifact.schemaVersion | Should -Be 3
        $artifact.PSObject.Properties.Name | Should -Not -Contain 'status'
        @($artifact.findings) | Should -BeNullOrEmpty
        $journal = Get-Content -LiteralPath $manifest.reviewers[0].fileGroupQueuePath -Raw | ConvertFrom-Json
        $journal.detectionStatus | Should -BeExactly 'complete'
        $validation = Invoke-WorkJson -ArgumentList @(
            'validate-review-work', '--manifest-path', $state.work.manifestPath,
            '--artifact-directory', $script:Findings, '--phase', 'detection'
        )
        $validation.isValid | Should -BeTrue
    }

    It 'reports the review status JSON contract for every phase' {
        $root = Join-Path ([IO.Path]::GetTempPath()) (
            'ss-ai-review-status-' + [guid]::NewGuid().ToString('N')
        )
        [IO.Directory]::CreateDirectory($root) | Out-Null
        try {
            $areas = Join-Path $root 'focus-areas'
            [IO.Directory]::CreateDirectory($areas) | Out-Null
            [IO.File]::WriteAllText((Join-Path $areas 'area.md'), 'Review correctness.')
            $files = @(
                @{ path = Join-Path $root 'source.rs'; sizeBytes = 1; change = 'modified' }
            )
            $groups = @(@{
                    groupId = 'group-001'
                    files = $files
                })
            $inventory = Join-Path $root 'inventory.json'
            $groupedInventory = Join-Path $root 'groups.json'
            Write-WorkJson -Path $inventory -Value $files
            Write-WorkJson -Path $groupedInventory -Value $groups
            $state = New-FilteredReviewWork -Root $root -Inventory $inventory `
                -Groups $groupedInventory -Areas $areas -OutputDirectory (Join-Path $root 'work') `
                -ArtifactDirectory (Join-Path $root 'findings') -Seal

            $cases = @(
                @{
                    Phase = 'filter'
                    ManifestPath = $state.filter.manifestPath
                    CountProperties = @('total', 'queued', 'completed', 'incomplete')
                    CollectionProperties = @(
                        'queuedGroupIds', 'completedGroupIds', 'incompleteClaims',
                        'remainingIncompleteIds'
                    )
                }
                @{
                    Phase = 'detection'
                    ManifestPath = $state.work.manifestPath
                    CountProperties = @(
                        'total', 'excluded', 'review', 'queued', 'completed', 'incomplete',
                        'failed', 'pendingWriteups'
                    )
                    CollectionProperties = @(
                        'queuedReviewerIds', 'completedReviewerIds', 'failedReviewers',
                        'incompleteReviewers', 'remainingIncompleteIds'
                    )
                }
                @{
                    Phase = 'writeups'
                    ManifestPath = $state.work.manifestPath
                    CountProperties = @('totalWriteups', 'materialized', 'pending')
                    CollectionProperties = @(
                        'incompleteDetectionReviewerIds', 'remainingPendingWriteups'
                    )
                }
            )
            foreach ($case in $cases) {
                $result = Invoke-WorkCommand -ArgumentList @(
                    'review-status', '--phase', $case.Phase, '--manifest-path', $case.ManifestPath
                )
                $result.exitCode | Should -Be 0 -Because $result.errors
                $result.errors | Should -BeNullOrEmpty
                $status = $result.output | ConvertFrom-Json
                $status.schemaVersion | Should -Be 1
                $status.phase | Should -BeExactly $case.Phase
                $status.manifestPath | Should -BeExactly $case.ManifestPath
                @($case.CountProperties) | ForEach-Object {
                    $status.counts.PSObject.Properties.Name | Should -Contain $_
                }
                @($case.CollectionProperties) | ForEach-Object {
                    $status.PSObject.Properties.Name | Should -Contain $_
                }
                $status.allComplete | Should -BeOfType ([bool])
            }
        } finally {
            [IO.Directory]::Delete($root, $true)
        }
    }

    It 'publishes inputs, journals coverage and findings, and validates the finished work' {
        $inventory = Join-Path $script:Root 'published-inventory.json'
        $groups = Join-Path $script:Root 'published-groups.json'
        $input = Invoke-WorkJson -ArgumentList @(
            'set-review-input', '--kind', 'inventory', '--input-path', $script:Inventory, '--path', $inventory
        )
        $input.count | Should -Be $script:Files.Count
        $input = Invoke-WorkJson -ArgumentList @(
            'set-review-input', '--kind', 'groups', '--input-path', $script:GroupedInventory,
            '--path', $groups, '--inventory-path', $inventory
        )
        $input.count | Should -Be $script:Groups.Count
        $resultState = New-FilteredReviewWork -Root $script:Root -Inventory $inventory `
            -Groups $groups -Areas $script:Areas -OutputDirectory $script:Work `
            -ArtifactDirectory $script:Findings -MaxGroupsPerReviewer 2 -Seal
        $workProcess = @{
            exitCode = 0
            errors = ''
            output = $resultState.work | ConvertTo-Json -Depth 30 -Compress
        }
        $workProcess.exitCode | Should -Be 0 -Because $workProcess.errors
        $work = $workProcess.output | ConvertFrom-Json
        {
            Assert-OneFocusInitializationReceipt -Events @(@{
                success = $true
                tool_name = 'powershell'
                args = @{ command = 'ss-ai workflow create-review-work --output-directory work' }
                result = @{ content = $workProcess.output }
            })
        } | Should -Not -Throw
        $work.fileCount | Should -Be $script:Files.Count
        $work.groupCount | Should -Be $script:Groups.Count
        $manifest = Get-Content -LiteralPath $work.manifestPath -Raw | ConvertFrom-Json
        $manifest.schemaVersion | Should -Be 4
        @($manifest.reviewers[0].assignedGroupIds) | Should -Be @($script:Groups.groupId)
        $manifest.reviewers[0].focusAreaId | Should -BeExactly 'focus-001'
        $manifest.reviewers[0].shardIndex | Should -Be 1
        $manifest.reviewers[0].shardCount | Should -Be 1
        $claim = Invoke-WorkJson -ArgumentList @('next-review-item', '--queue-path', $work.focusAreaQueuePath)
        $worker = $claim.item
        $worker.reviewerId | Should -BeExactly $manifest.reviewers[0].reviewerId
        $claimedQueue = Get-Content -LiteralPath $work.focusAreaQueuePath -Raw | ConvertFrom-Json
        @($claimedQueue.claimed).Count | Should -Be 1
        $claimedQueue.claimed[0].attemptName | Should -BeNullOrEmpty
        (Invoke-WorkJson -ArgumentList @('next-review-item', '--queue-path', $work.focusAreaQueuePath)).exhausted | Should -BeTrue

        $queue = $worker.fileGroupQueuePath
        $queueState = Invoke-WorkJson -ArgumentList @(
            'initialize-review-queue', '--inventory-path', $work.inventoryPath,
            '--file-groups-path', $work.fileGroupsPath, '--queue-path', $queue, '--resume'
        )
        $queueState.groupCount | Should -Be $script:Groups.Count
        $queueState.fileCount | Should -Be $script:Files.Count
        $incomplete = Invoke-WorkJson -ArgumentList @(
            'validate-review-work', '--artifact-directory', $script:Findings, '--manifest-path', $work.manifestPath
        )
        $incomplete.isValid | Should -BeFalse
        @($incomplete.incompleteReviewers) | Should -Be @($worker.reviewerId)
        $created = Invoke-WorkJson -ArgumentList @(
            'initialize-finding', '--output-directory', $script:Findings,
            '--reviewer-id', $worker.reviewerId, '--focus-area', $worker.focusArea, '--queue-path', $queue,
            '--resume'
        )
        $artifact = $created.artifactPath
        $premature = Invoke-WorkCommand -ArgumentList @(
            'complete-review-detection', '--artifact-path', $artifact, '--queue-path', $queue,
            '--inventory-path', $work.inventoryPath, '--file-groups-path', $work.fileGroupsPath
        )
        $premature.exitCode | Should -Not -Be 0
        $premature.output | Should -BeNullOrEmpty
        (Get-Content -LiteralPath $queue -Raw | ConvertFrom-Json).detectionStatus | Should -Be 'open'

        $finding = Join-Path $script:Root 'finding.json'
        Write-WorkJson -Path $finding -Value @{
            title = 'Preserve data'; description = 'A concrete problem.'; reasoning = 'Evidence supports this.'
            consequence = 'Data can be lost.'; recommendedAction = 'Retain data.'
            anchor = @{ kind = 'file'; path = 'new [file].rs' }
        }
        $writeupIds = @()
        foreach ($group in $script:Groups) {
            $claim = Invoke-WorkJson -ArgumentList @('next-review-item', '--queue-path', $queue)
            $claim.exhausted | Should -BeFalse
            $claim.item.groupId | Should -BeExactly $group.groupId
            @($claim.item.files.path) | Should -Be @($group.files.path)
            $batch = @{
                schemaVersion = 3; groupId = $claim.item.groupId
                assessments = @($claim.item.files | ForEach-Object {
                    @{ groupId = $claim.item.groupId; path = $_.path; disposition = 'reviewed'; scope = ''; reason = '' }
                })
                findingIds = @()
                pendingFindings = @(if ($group.groupId -eq 'group-001') {
                    @{ assessment = 'Preserve data before replacing the buffer.' }
                })
            }
            $batchPath = Join-Path $script:Root "$($group.groupId).json"
            Write-WorkJson -Path $batchPath -Value $batch
            $completed = Invoke-WorkJson -ArgumentList @(
                'complete-review-batch', '--queue-path', $queue, '--inventory-path', $work.inventoryPath,
                '--file-groups-path', $work.fileGroupsPath, '--artifact-path', $artifact, '--batch-path', $batchPath
            )
            $completed.groupId | Should -BeExactly $group.groupId
            $writeupIds += @($completed.writeupIds)
        }
        (Invoke-WorkJson -ArgumentList @('next-review-item', '--queue-path', $queue)).exhausted | Should -BeTrue
        (Invoke-WorkJson -ArgumentList @(
            'complete-review-detection', '--artifact-path', $artifact, '--queue-path', $queue,
            '--inventory-path', $work.inventoryPath, '--file-groups-path', $work.fileGroupsPath,
            '--diagnostics-path', (Join-Path $script:Root "$($worker.reviewerId)-diagnostics.json")
        )).detectionStatus | Should -BeExactly 'complete'
        $validation = Invoke-WorkJson -ArgumentList @(
            'validate-review-work', '--artifact-directory', $script:Findings, '--manifest-path', $work.manifestPath,
            '--phase', 'detection'
        )
        $validation.isValid | Should -BeTrue
        $listed = Invoke-WorkJson -ArgumentList @(
            'list-pending-writeups', '--manifest-path', $work.manifestPath
        )
        $listed.complete | Should -BeTrue
        @($listed.items).Count | Should -Be 1
        $findingId = (Invoke-WorkJson -ArgumentList @(
            'add-finding', '--artifact-path', $artifact, '--finding-path', $finding,
            '--origin', 'reviewer', '--queue-path', $queue,
            '--writeup-id', @($writeupIds)[0]
        )).findingId
        $validation = Invoke-WorkJson -ArgumentList @(
            'validate-review-work', '--artifact-directory', $script:Findings, '--manifest-path', $work.manifestPath,
            '--phase', 'writeups'
        )
        $validation.isValid | Should -BeTrue
        $index = Join-Path $script:Root 'finding-index.json'
        $indexed = Invoke-WorkJson -ArgumentList @(
            'finding-index', '--reviewer-directory', $script:Findings, '--output-path', $index,
            '--manifest-path', $work.manifestPath
        )
        $indexed.findingCount | Should -Be 1
        $finished = Get-Content -LiteralPath $artifact -Raw | ConvertFrom-Json
        $finished.findings[0].id | Should -BeExactly $findingId
        (Get-Content -LiteralPath $queue -Raw | ConvertFrom-Json).completedGroupIds.Count | Should -Be $script:Groups.Count
    }
}
