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

    It 'validates reviewWork v2 shard identity and complete group assignment' {
        $reviewWorkSchema = Get-WorkflowRecordSchema -Definition reviewWork
        $record = @{
            schemaVersion = 2
            inventoryPath = Join-Path $TestDrive 'inventory.json'
            fileGroupsPath = Join-Path $TestDrive 'groups.json'
            focusAreaQueuePath = Join-Path $TestDrive 'focus-areas.json'
            reviewers = @(@{
                reviewerId = 'focus-001-p01'
                focusAreaId = 'focus-001'
                focusArea = Join-Path $TestDrive 'focus-001.md'
                focusAreaSha256 = 'A' * 64
                shardIndex = 1
                shardCount = 2
                assignedGroupIds = @('group-001')
                fileGroupQueuePath = Join-Path $TestDrive 'focus-001-p01.json'
            })
        }
        Test-Json -Json (ConvertTo-Json -InputObject $record -Depth 20) -Schema $reviewWorkSchema |
            Should -BeTrue

        $record.schemaVersion = 1
        Test-Json -Json (ConvertTo-Json -InputObject $record -Depth 20) -Schema $reviewWorkSchema `
            -ErrorAction SilentlyContinue | Should -BeFalse
        $record.schemaVersion = 2
        foreach ($property in @(
                'focusAreaId', 'focusAreaSha256', 'shardIndex', 'shardCount', 'assignedGroupIds'
            )) {
            $invalid = $record | ConvertTo-Json -Depth 20 | ConvertFrom-Json -AsHashtable
            $invalid.reviewers[0].Remove($property)
            Test-Json -Json (ConvertTo-Json -InputObject $invalid -Depth 20) -Schema $reviewWorkSchema `
                -ErrorAction SilentlyContinue | Should -BeFalse
        }
    }

    It 'validates fileGroupJournal v5 private assignments' {
        $journalSchema = Get-WorkflowRecordSchema -Definition fileGroupJournal
        $record = @{
            schemaVersion = 5
            kind = 'fileGroups'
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
        $record.schemaVersion = 4
        Test-Json -Json (ConvertTo-Json -InputObject $record -Depth 20) -Schema $journalSchema `
            -ErrorAction SilentlyContinue | Should -BeFalse
        $record.schemaVersion = 5
        $record.assignedGroupIds = @()
        Test-Json -Json (ConvertTo-Json -InputObject $record -Depth 20) -Schema $journalSchema `
            -ErrorAction SilentlyContinue | Should -BeFalse
        $record.assignedGroupIds = @('group-001')
        $record.Remove('assignedGroupIds')
        Test-Json -Json (ConvertTo-Json -InputObject $record -Depth 20) -Schema $journalSchema `
            -ErrorAction SilentlyContinue | Should -BeFalse
    }
}
