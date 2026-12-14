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

    It 'validates reviewWork v3 filter handoff and complete group assignment' {
        $reviewWorkSchema = Get-WorkflowRecordSchema -Definition reviewWork
        $record = @{
            schemaVersion = 3
            inventoryPath = Join-Path $TestDrive 'inventory.json'
            fileGroupsPath = Join-Path $TestDrive 'groups.json'
            focusAreaQueuePath = Join-Path $TestDrive 'focus-areas.json'
            filterManifestPath = Join-Path $TestDrive 'review-filter\manifest.json'
            filterDecisionsPath = Join-Path $TestDrive 'review-work\filter-decisions.json'
            filterDecisionsSha256 = 'A' * 64
            scopePath = Join-Path $TestDrive 'review-filter\scope.md'
            overviewPath = Join-Path $TestDrive 'review-filter\overview.md'
            includePreExisting = $false
            repositoryInstructions = $false
            repositoryRoot = $TestDrive
            snapshot = @{
                inventorySha256 = 'B' * 64
                fileGroupsSha256 = 'C' * 64
            }
            reviewers = @(@{
                reviewerId = 'focus-001-p01'
                focusAreaId = 'focus-001'
                focusArea = Join-Path $TestDrive 'focus-001.md'
                focusAreaSha256 = 'A' * 64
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
        $record.schemaVersion = 3
        foreach ($property in @(
                'focusAreaId', 'focusAreaSha256', 'shardIndex', 'shardCount', 'assignedGroupIds',
                'dispatch'
            )) {
            $invalid = $record | ConvertTo-Json -Depth 20 | ConvertFrom-Json -AsHashtable
            $invalid.reviewers[0].Remove($property)
            Test-Json -Json (ConvertTo-Json -InputObject $invalid -Depth 20) -Schema $reviewWorkSchema `
                -ErrorAction SilentlyContinue | Should -BeFalse
        }
    }

    It 'validates precursor filter records and phase-specific assignments' {
        $snapshot = @{
            inventorySha256 = 'A' * 64; fileGroupsSha256 = 'B' * 64
            focusAreasSha256 = 'C' * 64; scopeSha256 = 'D' * 64; overviewSha256 = 'E' * 64
        }
        $decision = @{
            schemaVersion = 1; filterSnapshot = $snapshot; groupId = 'group-001'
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
            schemaVersion = 1; filterSnapshot = $snapshot
            repositoryRoot = $TestDrive; scopePath = Join-Path $TestDrive 'review-filter\scope.md'
            overviewPath = Join-Path $TestDrive 'review-filter\overview.md'
            includePreExisting = $false; repositoryInstructions = $false
            inventoryPath = Join-Path $TestDrive 'review-filter\inventory.json'
            fileGroupsPath = Join-Path $TestDrive 'review-filter\groups.json'
            focusAreaDirectory = Join-Path $TestDrive 'review-filter\focus-areas'
            catalogPath = Join-Path $TestDrive 'review-filter\catalog.md'
            catalogSha256 = 'F' * 64; queuePath = Join-Path $TestDrive 'review-filter\queue.json'
            decisionsDirectory = Join-Path $TestDrive 'review-filter\decisions'
            sealedDecisionsPath = Join-Path $TestDrive 'review-filter\sealed.json'
            focusAreas = @(@{
                focusAreaId = 'focus-001'; title = 'Correctness'
                fileName = 'focus-001.md'; focusAreaPath = Join-Path $TestDrive 'focus-001.md'
                focusAreaSha256 = 'A' * 64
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
            schemaVersion = 1; filterSnapshot = $snapshot
            focusAreas = @(@{
                focusAreaId = 'focus-001'; fileName = 'focus-001.md'
                focusAreaSha256 = 'A' * 64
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
            schemaVersion = 1; phase = 'filter'; resume = $false
            diagnosticsPath = Join-Path $TestDrive 'diagnostics.json'
            contextPath = $null; groupId = 'group-001'
            manifestPath = Join-Path $TestDrive 'review-filter\manifest.json'
            filterSnapshot = $snapshot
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
            schemaVersion = 1; phase = 'focusAreas'; resume = $false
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
    }

    It 'validates fileGroupJournal v6 private assignments' {
        $journalSchema = Get-WorkflowRecordSchema -Definition fileGroupJournal
        $record = @{
            schemaVersion = 6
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
        $record.schemaVersion = 6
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
}
