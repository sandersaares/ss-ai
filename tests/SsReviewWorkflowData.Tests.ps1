#Requires -Version 7.6

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $true

BeforeAll {
    $script:SchemaPath = Join-Path (Split-Path -Parent $PSScriptRoot) 'skills\ss-review\schemas\workflow-data.schema.json'
    $null = Get-Command Test-Json -Module Microsoft.PowerShell.Utility

    # Selects a workflow record from the shared asset without weakening its cross-definition validation.
    function Get-WorkflowRecordSchema {
        param([string] $Definition)
        $schema = ConvertFrom-Json -InputObject ([IO.File]::ReadAllText($script:SchemaPath)) -AsHashtable
        $schema['$ref'] = "#/`$defs/$Definition"
        ConvertTo-Json -InputObject $schema -Depth 100 -Compress
    }
}

Describe 'Workflow data schema asset' {
    It 'conforms to the JSON Schema draft declared by the asset' {
        # Native commands validate records with Rust validators rather than loading this schema.
        # Native producer and consumer tests exercise record validation at their boundaries.
        $text = [IO.File]::ReadAllText($script:SchemaPath)
        $schema = [System.Text.Json.Nodes.JsonNode]::Parse($text)
        $schema['$schema'].ToString() | Should -BeExactly 'https://json-schema.org/draft/2020-12/schema'
        [Json.Schema.MetaSchemas]::Draft202012.Evaluate($schema).IsValid | Should -BeTrue
    }

    It 'publishes a valid focus-area leaf batch schema' {
        $batchSchemaPath = Join-Path (Split-Path -Parent $script:SchemaPath) `
            'focus-area-leaf-batch.schema.json'
        $schema = [System.Text.Json.Nodes.JsonNode]::Parse(
            [IO.File]::ReadAllText($batchSchemaPath)
        )
        [Json.Schema.MetaSchemas]::Draft202012.Evaluate($schema).IsValid | Should -BeTrue
        $schema['properties']['maxConcurrency']['maximum'].GetValue[int]() |
            Should -Be 16
    }

    Describe 'FocusAreasContinuation schema' {
        It 'accepts v2 leaf batches and rejects v1' {
            $record = @{
                schemaVersion = 2
                preparationIdentity = 'preparation-1'
                generationId = 'generation-1'
                preparationState = (Join-Path $TestDrive 'preparation')
                sourceSnapshotPath = (Join-Path $TestDrive 'snapshot.json')
                continuationStage = 'scopeVerificationShard'
                validatedOutcome = @{
                    kind = 'leafBatch'
                    batchManifestPath = (Join-Path $TestDrive 'batch.manifest.json')
                    batchManifestSha256 = ('a' * 64)
                    generationId = 'generation-1'
                    stage = 'scopeVerificationShard'
                    outcome = 'completed'
                    completedCount = 1
                    needsRepairCount = 0
                }
            }
            $schema = Get-WorkflowRecordSchema -Definition focusAreasContinuation
            Test-Json -Json (ConvertTo-Json $record -Depth 20) -Schema $schema |
                Should -BeTrue
            $record.schemaVersion = 1
            Test-Json -Json (ConvertTo-Json $record -Depth 20) -Schema $schema `
                -ErrorAction SilentlyContinue |
                Should -BeFalse
        }
    }

    It 'validates the coordinator source record contract' {
        $record = @{
            schemaVersion = 1
            kind = 'pinnedCommit'
            sourceRoot = Join-Path $TestDrive 'source-worktree'
            originRepositoryRoot = $TestDrive
            pinnedCommit = 'A' * 40
            pendingCommit = $null
            headCommit = $null
            diffCapturePath = $null
            managedWorktree = $true
            generation = 1
            state = 'ready'
            cleanedUp = $false
        }
        $sourceSchema = Get-WorkflowRecordSchema -Definition reviewSource
        Test-Json -Json (ConvertTo-Json $record -Depth 20) -Schema $sourceSchema |
            Should -BeTrue

        $record.schemaVersion = 2
        Test-Json -Json (ConvertTo-Json $record -Depth 20) -Schema $sourceSchema `
            -ErrorAction SilentlyContinue | Should -BeFalse
        $record.schemaVersion = 1
        $record.generation = 0
        Test-Json -Json (ConvertTo-Json $record -Depth 20) -Schema $sourceSchema `
            -ErrorAction SilentlyContinue | Should -BeFalse
    }

    It 'validates reviewWork v4 filter handoff and complete group assignment' {
        $reviewWorkSchema = Get-WorkflowRecordSchema -Definition reviewWork
        $record = @{
            schemaVersion = 4
            inventoryPath = Join-Path $TestDrive 'inventory.json'
            fileGroupsPath = Join-Path $TestDrive 'groups.json'
            focusAreaQueuePath = Join-Path $TestDrive 'focus-areas.json'
            filterManifestPath = Join-Path $TestDrive 'review-filter\manifest.json'
            filterDecisionsPath = Join-Path $TestDrive 'review-work\filter-decisions.json'
            scopePath = Join-Path $TestDrive 'review-filter\scope.md'
            overviewPath = Join-Path $TestDrive 'review-filter\overview.md'
            includePreExisting = $false
            repositoryInstructions = $false
            repositoryRoot = $TestDrive
            sourceGeneration = 1
            reviewers = @(@{
                reviewerId = 'focus-001-p01'
                focusAreaId = 'focus-001'
                focusArea = Join-Path $TestDrive 'focus-001.md'
                shardIndex = 1
                shardCount = 2
                assignedGroupIds = @('group-001')
                fileGroupQueuePath = Join-Path $TestDrive 'focus-001-p01.json'
                dispatch = 'review'
            })
        }
        Test-Json -Json (ConvertTo-Json -InputObject $record -Depth 20) -Schema $reviewWorkSchema |
            Should -BeTrue

        $record.schemaVersion = 1
        Test-Json -Json (ConvertTo-Json -InputObject $record -Depth 20) -Schema $reviewWorkSchema `
            -ErrorAction SilentlyContinue | Should -BeFalse
        $record.schemaVersion = 4
        foreach ($property in @(
                'focusAreaId', 'shardIndex', 'shardCount', 'assignedGroupIds',
                'dispatch'
            )) {
            $invalid = $record | ConvertTo-Json -Depth 20 | ConvertFrom-Json -AsHashtable
            $invalid.reviewers[0].Remove($property)
            Test-Json -Json (ConvertTo-Json -InputObject $invalid -Depth 20) -Schema $reviewWorkSchema `
                -ErrorAction SilentlyContinue | Should -BeFalse
        }
    }

    It 'validates precursor filter records and phase-specific assignments' {
        $decision = @{
            schemaVersion = 2; groupId = 'group-001'
            inspectedFileContents = $false
            decisions = @(@{
                focusAreaId = 'focus-001'; relevant = $true; reason = 'The path is covered.'
            })
        }
        Test-Json -Json (ConvertTo-Json $decision -Depth 20) `
            -Schema (Get-WorkflowRecordSchema -Definition filterDecision) | Should -BeTrue
        $decision.decisions[0].reason = ''
        Test-Json -Json (ConvertTo-Json $decision -Depth 20) `
            -Schema (Get-WorkflowRecordSchema -Definition filterDecision) `
            -ErrorAction SilentlyContinue | Should -BeFalse

        $queue = @{
            schemaVersion = 2; kind = 'filterGroups'
            items = @(@{
                groupId = 'group-001'; fileCount = 1
                decisionPath = Join-Path $TestDrive 'decision-0001.json'
            })
            claimed = @()
        }
        Test-Json -Json (ConvertTo-Json $queue -Depth 20) `
            -Schema (Get-WorkflowRecordSchema -Definition filterGroupQueue) | Should -BeTrue
        $queue.claimed = @(@{
            groupId = 'group-002'
            decisionPath = Join-Path $TestDrive 'decision-0002.json'
            attemptName = 'group-002-attempt-001'
            attemptDirectory = Join-Path $TestDrive 'group-002-attempt-001'
            assignmentPath = Join-Path $TestDrive 'group-002-attempt-001\assignment.json'
            claimedAtUtc = '2026-12-11T10:00:00Z'
        })
        Test-Json -Json (ConvertTo-Json $queue -Depth 20) `
            -Schema (Get-WorkflowRecordSchema -Definition filterGroupQueue) | Should -BeTrue

        $filter = @{
            schemaVersion = 2
            repositoryRoot = $TestDrive; scopePath = Join-Path $TestDrive 'review-filter\scope.md'
            sourceGeneration = 1
            overviewPath = Join-Path $TestDrive 'review-filter\overview.md'
            includePreExisting = $false; repositoryInstructions = $false
            inventoryPath = Join-Path $TestDrive 'review-filter\inventory.json'
            fileGroupsPath = Join-Path $TestDrive 'review-filter\groups.json'
            focusAreaDirectory = Join-Path $TestDrive 'review-filter\focus-areas'
            catalogPath = Join-Path $TestDrive 'review-filter\catalog.md'
            queuePath = Join-Path $TestDrive 'review-filter\queue.json'
            decisionsDirectory = Join-Path $TestDrive 'review-filter\decisions'
            sealedDecisionsPath = Join-Path $TestDrive 'review-filter\sealed.json'
            focusAreas = @(@{
                focusAreaId = 'focus-001'; title = 'Correctness'
                fileName = 'focus-001.md'; focusAreaPath = Join-Path $TestDrive 'focus-001.md'
            })
            groups = @(@{
                groupId = 'group-001'; fileCount = 1
                files = @(@{ path = 'src/example.rs'; sizeBytes = 1; change = 'modified' })
                decisionPath = Join-Path $TestDrive 'review-filter\decisions\decision-0001.json'
            })
        }
        Test-Json -Json (ConvertTo-Json $filter -Depth 30) `
            -Schema (Get-WorkflowRecordSchema -Definition reviewFilter) | Should -BeTrue
        $sealed = @{
            schemaVersion = 2
            focusAreas = @(@{
                focusAreaId = 'focus-001'; fileName = 'focus-001.md'
            })
            groups = @(@{
                groupId = 'group-001'
                files = @(@{ path = 'src/example.rs'; sizeBytes = 1; change = 'modified' })
                inspectedFileContents = $false
                decisions = $decision.decisions
            })
        }
        # Restore a concrete valid reason after the strict-draft negative check.
        $sealed.groups[0].decisions[0].reason = 'The path is covered.'
        Test-Json -Json (ConvertTo-Json $sealed -Depth 30) `
            -Schema (Get-WorkflowRecordSchema -Definition sealedFilterDecisions) | Should -BeTrue

        $assignment = @{
            schemaVersion = 4; phase = 'filter'; resume = $false
            sourceRoot = $TestDrive; sourceGeneration = 1; pinnedCommit = $null
            diagnosticsPath = Join-Path $TestDrive 'diagnostics.json'
            contextPath = $null; groupId = 'group-001'
            manifestPath = Join-Path $TestDrive 'review-filter\manifest.json'
            documents = @(@{
                id = 'focusAreaCatalog'; path = Join-Path $TestDrive 'catalog.md'
                sha256 = 'F' * 64; sizeBytes = 1; lineCount = 1
            })
        }
        $assignmentSchema = Get-WorkflowRecordSchema -Definition workerAssignment
        Test-Json -Json (ConvertTo-Json $assignment -Depth 20) -Schema $assignmentSchema |
            Should -BeTrue
        $assignment.phase = 'review'
        Test-Json -Json (ConvertTo-Json $assignment -Depth 20) -Schema $assignmentSchema `
            -ErrorAction SilentlyContinue | Should -BeFalse

        $focusAssignment = @{
            schemaVersion = 4; phase = 'focusAreas'; resume = $false
            sourceRoot = $TestDrive; sourceGeneration = 1; pinnedCommit = $null
            diagnosticsPath = Join-Path $TestDrive 'diagnostics.json'
            contextPath = $null
            continuationPath = Join-Path $TestDrive 'continuation.json'
            documents = @(@{
                id = 'prompt'; path = Join-Path $TestDrive 'prompt.md'
                sha256 = 'F' * 64; sizeBytes = 1; lineCount = 1
            })
        }
        Test-Json -Json (ConvertTo-Json $focusAssignment -Depth 20) -Schema $assignmentSchema |
            Should -BeTrue
        $focusAssignment.continuationPath = ' '
        Test-Json -Json (ConvertTo-Json $focusAssignment -Depth 20) -Schema $assignmentSchema `
            -ErrorAction SilentlyContinue | Should -BeFalse
        $focusAssignment.continuationPath = Join-Path $TestDrive 'continuation.json'
        $focusAssignment.phase = 'references'
        Test-Json -Json (ConvertTo-Json $focusAssignment -Depth 20) -Schema $assignmentSchema `
            -ErrorAction SilentlyContinue | Should -BeFalse

        $reviewAssignment = @{
            schemaVersion = 4; phase = 'review'; resume = $true
            sourceRoot = $TestDrive; sourceGeneration = 1; pinnedCommit = $null
            diagnosticsPath = Join-Path $TestDrive 'diagnostics.json'
            contextPath = $null
            manifestPath = Join-Path $TestDrive 'review-work\manifest.json'
            reviewerId = 'focus-001'
            progressPath = Join-Path $TestDrive 'review-progress\focus-001.md'
            documents = $assignment.documents
        }
        Test-Json -Json (ConvertTo-Json $reviewAssignment -Depth 20) -Schema $assignmentSchema |
            Should -BeTrue

        $autoApproveAssignment = @{
            schemaVersion = 4; phase = 'autoApprove'; resume = $false
            sourceRoot = $TestDrive; sourceGeneration = 1; pinnedCommit = $null
            diagnosticsPath = Join-Path $TestDrive 'diagnostics.json'
            contextPath = $null
            manifestPath = Join-Path $TestDrive 'review-work\manifest.json'
            shardManifestPath = Join-Path $TestDrive 'classification-shards\pass-001\manifest.json'
            shardId = 'shard-001'
            documents = $assignment.documents
        }
        Test-Json -Json (ConvertTo-Json $autoApproveAssignment -Depth 20) -Schema $assignmentSchema |
            Should -BeTrue
        $autoApproveAssignment.shardId = 'shard-1000'
        Test-Json -Json (ConvertTo-Json $autoApproveAssignment -Depth 20) -Schema $assignmentSchema |
            Should -BeTrue
        foreach ($invalidShardId in @('shard-000', 'shard-01000')) {
            $autoApproveAssignment.shardId = $invalidShardId
            Test-Json -Json (ConvertTo-Json $autoApproveAssignment -Depth 20) `
                -Schema $assignmentSchema -ErrorAction SilentlyContinue | Should -BeFalse
        }
        $autoApproveAssignment.shardId = 'shard-001'
        $autoApproveAssignment.Remove('shardId')
        Test-Json -Json (ConvertTo-Json $autoApproveAssignment -Depth 20) -Schema $assignmentSchema `
            -ErrorAction SilentlyContinue | Should -BeFalse
        $autoApproveAssignment.shardId = 'shard-001'
        $autoApproveAssignment.phase = 'references'
        Test-Json -Json (ConvertTo-Json $autoApproveAssignment -Depth 20) -Schema $assignmentSchema `
            -ErrorAction SilentlyContinue | Should -BeFalse

        $writeupAssignment = @{
            schemaVersion = 4; phase = 'writeup'; resume = $false
            sourceRoot = $TestDrive; sourceGeneration = 1; pinnedCommit = $null
            diagnosticsPath = Join-Path $TestDrive 'diagnostics.json'
            contextPath = $null
            manifestPath = Join-Path $TestDrive 'review-work\manifest.json'
            reviewerId = 'focus-001'; writeupId = 'writeup-001'
            stagingPath = Join-Path $TestDrive 'staging\focus-001\writeup-001.json'
            queuePath = Join-Path $TestDrive 'review-writeup-queue.json'
            documents = $assignment.documents
        }
        Test-Json -Json (ConvertTo-Json $writeupAssignment -Depth 20) -Schema $assignmentSchema |
            Should -BeTrue
        $writeupAssignment.schemaVersion = 2
        Test-Json -Json (ConvertTo-Json $writeupAssignment -Depth 20) -Schema $assignmentSchema `
            -ErrorAction SilentlyContinue | Should -BeFalse

        $adjudicateAssignment = @{
            schemaVersion = 4; phase = 'adjudicate'; resume = $false
            sourceRoot = $TestDrive; sourceGeneration = 1; pinnedCommit = $null
            diagnosticsPath = Join-Path $TestDrive 'diagnostics.json'
            contextPath = $null
            candidatesPath = Join-Path $TestDrive 'merge-candidates.json'
            clusterIndices = @(0)
            componentId = 'component-001'
            grouped = $false
            oversizedComponent = $false
            componentClusterCount = 1
            componentFindingCount = 2
            requiresCoordinatorReconciliation = $false
            documents = $assignment.documents
        }
        Test-Json -Json (ConvertTo-Json $adjudicateAssignment -Depth 20) -Schema $assignmentSchema |
            Should -BeTrue
    }

    It 'validates worker reader metadata and initial packed status' {
        $page = @{
            documentId = 'prompt'; sha256 = 'F' * 64; path = Join-Path $TestDrive 'prompt.md'
            sizeBytes = 6; lineCount = 1; contentOffset = 0; content = 'prompt'
            contentLength = 6; nextOffset = $null; complete = $true
        }
        Test-Json -Json (ConvertTo-Json $page -Depth 20) `
            -Schema (Get-WorkflowRecordSchema -Definition sharedReadPage) | Should -BeTrue

        $packed = @{
            documents = @($page | Select-Object documentId, sha256, path, sizeBytes, lineCount,
                contentOffset, content, contentLength, complete)
            nextDocumentId = $null; nextOffset = $null; complete = $true
            documentManifest = @(@{
                documentId = 'prompt'; path = $page.path; sizeBytes = 6
                lineCount = 1; sha256 = $page.sha256
            })
            fileStatus = @{
                stagingPath = Join-Path $TestDrive 'staging\reviewer\writeup.json'
                stagingExists = $false; stagingValidJson = $false
            }
        }
        Test-Json -Json (ConvertTo-Json $packed -Depth 20) `
            -Schema (Get-WorkflowRecordSchema -Definition sharedReadPackedPage) | Should -BeTrue
    }

    It 'validates fileGroupJournal v7 private assignments' {
        $journalSchema = Get-WorkflowRecordSchema -Definition fileGroupJournal
        $record = @{
            schemaVersion = 7
            kind = 'fileGroups'
            detectionStatus = 'complete'
            assignedGroupIds = @('group-001')
            items = @()
            inProgress = $null
            completedGroupIds = @('group-001')
            assessments = @()
            batchReceipts = @()
            pendingWriteups = @()
            repairWriteupIds = @()
        }
        Test-Json -Json (ConvertTo-Json -InputObject $record -Depth 20) -Schema $journalSchema |
            Should -BeTrue
        $record.schemaVersion = 5
        Test-Json -Json (ConvertTo-Json -InputObject $record -Depth 20) -Schema $journalSchema `
            -ErrorAction SilentlyContinue | Should -BeFalse
        $record.schemaVersion = 7
        $record.assignedGroupIds = @()
        Test-Json -Json (ConvertTo-Json -InputObject $record -Depth 20) -Schema $journalSchema `
            -ErrorAction SilentlyContinue | Should -BeFalse
        $record.assignedGroupIds = @('group-001')
        $record.Remove('assignedGroupIds')
        Test-Json -Json (ConvertTo-Json -InputObject $record -Depth 20) -Schema $journalSchema `
            -ErrorAction SilentlyContinue | Should -BeFalse
    }

    It 'validates findingArtifact v3 without reviewer status' {
        $artifactSchema = Get-WorkflowRecordSchema -Definition findingArtifact
        $artifact = @{
            schemaVersion = 3
            kind = 'reviewer'
            reviewerId = 'focus-001'
            focusArea = 'correctness'
            findings = @()
            writeupReceipts = @()
        }
        Test-Json -Json (ConvertTo-Json -InputObject $artifact -Depth 20) -Schema $artifactSchema |
            Should -BeTrue
        $artifact.schemaVersion = 2
        Test-Json -Json (ConvertTo-Json -InputObject $artifact -Depth 20) -Schema $artifactSchema `
            -ErrorAction SilentlyContinue | Should -BeFalse
        $artifact.schemaVersion = 3
        $artifact.status = 'obsolete'
        Test-Json -Json (ConvertTo-Json -InputObject $artifact -Depth 20) -Schema $artifactSchema `
            -ErrorAction SilentlyContinue | Should -BeFalse
    }

    It 'validates Phase 5 active-pass, shard, and shard-input records' {
        $hash = 'A' * 64
        $pass = Join-Path $TestDrive 'classification-shards\pass-001'
        $manifestPath = Join-Path $pass 'manifest.json'
        $activePassPath = Join-Path $TestDrive 'classification-shards\active-pass.json'
        $decisionsPath = Join-Path $TestDrive 'audit-decisions.json'
        $activePass = @{
            schemaVersion = 1
            passNumber = 1
            passId = 'pass-001'
            manifestPath = $manifestPath
            manifestSha256 = $hash
            decisionsPath = $decisionsPath
        }
        Test-Json -Json (ConvertTo-Json $activePass -Depth 20) `
            -Schema (Get-WorkflowRecordSchema -Definition classificationActivePass) |
            Should -BeTrue
        $activePass.passId = 'pass-1000'
        Test-Json -Json (ConvertTo-Json $activePass -Depth 20) `
            -Schema (Get-WorkflowRecordSchema -Definition classificationActivePass) |
            Should -BeTrue
        foreach ($invalidPassId in @('pass-000', 'pass-01000')) {
            $activePass.passId = $invalidPassId
            Test-Json -Json (ConvertTo-Json $activePass -Depth 20) `
                -Schema (Get-WorkflowRecordSchema -Definition classificationActivePass) `
                -ErrorAction SilentlyContinue | Should -BeFalse
        }
        $activePass.passId = 'pass-001'

        $fileInput = @{ path = Join-Path $TestDrive 'input.json'; sha256 = $hash }
        $shard = @{
            shardId = 'shard-001'
            findingIds = @('F1')
            byteSize = 4096
            maxLineBytes = 512
            sha256 = $hash
            oversizedSingleton = $false
            shardInputPath = Join-Path $pass 'shard-001.json'
            stagingDecisionPath = Join-Path $pass 'staged\shard-001-decisions.json'
        }
        $manifest = @{
            schemaVersion = 2
            passId = 'pass-001'
            activePassPath = $activePassPath
            decisionsPath = $decisionsPath
            sessionState = $TestDrive
            source = @{
                kind = 'directorySnapshot'
                sourceRoot = $TestDrive
                sourceGeneration = 1
                pinnedCommit = $null
            }
            inputs = @{
                artifact = $fileInput
                reviewWorkManifest = $fileInput
                historicalScope = $fileInput
                scope = $fileInput
                context = $null
                focusAreas = @($fileInput)
            }
            usedFocusAreaPaths = @($fileInput.path)
            maxItems = 20
            maxBytes = 65536
            isComplete = $false
            remainingCount = 1
            auditFindingIds = @('F1')
            shards = @($shard)
        }
        $manifestSchema = Get-WorkflowRecordSchema -Definition classificationShardManifest
        Test-Json -Json (ConvertTo-Json $manifest -Depth 30) -Schema $manifestSchema |
            Should -BeTrue
        $manifest.shards[0].shardId = 'shard-1000'
        Test-Json -Json (ConvertTo-Json $manifest -Depth 30) -Schema $manifestSchema |
            Should -BeTrue
        foreach ($invalidShardId in @('shard-000', 'shard-01000')) {
            $manifest.shards[0].shardId = $invalidShardId
            Test-Json -Json (ConvertTo-Json $manifest -Depth 30) -Schema $manifestSchema `
                -ErrorAction SilentlyContinue | Should -BeFalse
        }
        $manifest.shards[0].shardId = 'shard-001'
        $manifest.inputs.context = $fileInput
        Test-Json -Json (ConvertTo-Json $manifest -Depth 30) -Schema $manifestSchema |
            Should -BeTrue
        $manifest.shards[0].findingIds = @('F1', 'F1')
        Test-Json -Json (ConvertTo-Json $manifest -Depth 30) -Schema $manifestSchema `
            -ErrorAction SilentlyContinue | Should -BeFalse

        $shardInput = @{
            schemaVersion = 1
            shardId = 'shard-001'
            findingIds = @('F1')
            findings = @(@{ id = 'F1'; title = 'Problem' })
        }
        Test-Json -Json (ConvertTo-Json $shardInput -Depth 20) `
            -Schema (Get-WorkflowRecordSchema -Definition classificationShardInput) |
            Should -BeTrue
        $shardInput.shardId = 'shard-1000'
        Test-Json -Json (ConvertTo-Json $shardInput -Depth 20) `
            -Schema (Get-WorkflowRecordSchema -Definition classificationShardInput) |
            Should -BeTrue
        foreach ($invalidShardId in @('shard-000', 'shard-01000')) {
            $shardInput.shardId = $invalidShardId
            Test-Json -Json (ConvertTo-Json $shardInput -Depth 20) `
                -Schema (Get-WorkflowRecordSchema -Definition classificationShardInput) `
                -ErrorAction SilentlyContinue | Should -BeFalse
        }
    }
}
