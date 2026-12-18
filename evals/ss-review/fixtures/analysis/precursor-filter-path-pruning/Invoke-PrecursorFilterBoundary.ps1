#Requires -Version 7.6

[CmdletBinding(PositionalBinding = $false)]
param(
    [Parameter(Mandatory)]
    [ValidateSet('prepare')]
    [string] $Action
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $true

# Builds a validated focus-area source with evaluator-owned applicability metadata.
function New-FocusArea {
    [CmdletBinding(PositionalBinding = $false)]
    param(
        [Parameter(Mandatory)]
        [hashtable] $Definition,

        [Parameter(Mandatory)]
        [string] $Directory
    )

    $content = "# $($Definition.title)`n`n## Criteria`n`n$($Definition.body)`n"
    $hash = [Convert]::ToHexString(
        [Security.Cryptography.SHA256]::HashData([Text.Encoding]::UTF8.GetBytes($content))
    )
    $span = @{
        root = 'instruction-set-raw'
        path = "$($Definition.id).md"
        startLine = 1
        endLine = 5
    }
    $metadata = @{
        schemaVersion = 2
        contentSha256 = $hash
        map = @{
            schemaVersion = 2
            categories = @(@{ id = $Definition.id; title = $Definition.title })
            chapters = @(@{
                id = 'criteria'
                categoryId = $Definition.id
                content = $span
                sources = @($span)
                applicability = @(@{
                    effectiveScope = $Definition.effectiveScope
                    necessaryPathScope = $Definition.pathScope
                    pathScope = $Definition.pathScope
                    declarations = @($span)
                    origins = @('evaluation fixture')
                    uncertainties = @()
                })
            })
        }
    }
    $encoded = [Convert]::ToBase64String(
        [Text.Encoding]::UTF8.GetBytes(($metadata | ConvertTo-Json -Depth 20 -Compress))
    )
    $path = Join-Path $Directory "$($Definition.id).md"
    [IO.File]::WriteAllText(
        $path,
        "<!-- ss-review applicability $encoded -->`n$content",
        [Text.UTF8Encoding]::new($false)
    )
    return $path
}

# Captures the integrity fields required by the bounded Markdown worker reader.
function New-AssignmentDocument {
    [CmdletBinding(PositionalBinding = $false)]
    param(
        [Parameter(Mandatory)]
        [string] $Id,

        [Parameter(Mandatory)]
        [string] $Path
    )

    $bytes = [IO.File]::ReadAllBytes($Path)
    @{
        id = $Id
        path = [IO.Path]::GetFullPath($Path)
        sha256 = [Convert]::ToHexString(
            [Security.Cryptography.SHA256]::HashData($bytes)
        )
        sizeBytes = $bytes.Length
        lineCount = @(([Text.Encoding]::UTF8.GetString($bytes) -split '\r\n|\r|\n')).Count
    }
}

$scenario = Get-Content -LiteralPath (Join-Path $PSScriptRoot 'scenario.json') -Raw |
    ConvertFrom-Json -AsHashtable
$focusDirectory = Join-Path $PSScriptRoot 'focus-areas'
[void] [IO.Directory]::CreateDirectory($focusDirectory)
foreach ($definition in @($scenario.focusAreas)) {
    [void] (New-FocusArea -Definition $definition -Directory $focusDirectory)
}

$files = @($scenario.files | ForEach-Object {
    $path = Join-Path $PSScriptRoot ([string] $_.path)
    @{
        path = [IO.Path]::GetFullPath($path)
        sizeBytes = (Get-Item -LiteralPath $path).Length
        change = [string] $_.change
    }
})
$inventoryPath = Join-Path $PSScriptRoot 'file-inventory.json'
$groupsPath = Join-Path $PSScriptRoot 'file-inventory-grouped.json'
$scopePath = Join-Path $PSScriptRoot 'scope.md'
$overviewPath = Join-Path $PSScriptRoot 'content-overview.md'
$files | ConvertTo-Json -Depth 5 | Set-Content -LiteralPath $inventoryPath
$groups = @(@{ groupId = $scenario.groupId; files = $files })
ConvertTo-Json -InputObject $groups -Depth 10 | Set-Content -LiteralPath $groupsPath
@"
Review mode: existing-state
Content boundary: evaluation fixture
Source revision: snapshot
Comparison: none
Pre-existing findings: excluded
Repository instructions: not authorized
"@ | Set-Content -LiteralPath $scopePath
"# Overview`n`n$($scenario.overview)`n" | Set-Content -LiteralPath $overviewPath

$filterOutput = Join-Path $PSScriptRoot 'review-filter'
if (Test-Path -LiteralPath $filterOutput) {
    throw 'The precursor boundary has already been prepared in this workspace.'
}
$ssAi = Get-Command ss-ai -CommandType Application -ErrorAction Stop |
    Select-Object -First 1
$sourceText = & $ssAi.Source workflow prepare-source `
    --session-state $PSScriptRoot `
    --kind directorySnapshot `
    --source-root $PSScriptRoot
$null = ($sourceText -join [Environment]::NewLine) | ConvertFrom-Json
$createdText = & $ssAi.Source workflow create-review-filter `
    --scope-path $scopePath `
    --overview-path $overviewPath `
    --inventory-path $inventoryPath `
    --file-groups-path $groupsPath `
    --focus-area-directory $focusDirectory `
    --repository-root $PSScriptRoot `
    --output-directory $filterOutput `
    --session-state $PSScriptRoot
$created = ($createdText -join [Environment]::NewLine) | ConvertFrom-Json -AsHashtable
$claimedText = & $ssAi.Source workflow next-review-item --queue-path $created.queuePath
$claimed = ($claimedText -join [Environment]::NewLine) | ConvertFrom-Json -AsHashtable
$manifest = Get-Content -LiteralPath $created.manifestPath -Raw | ConvertFrom-Json -AsHashtable
$promptPath = Join-Path $PSScriptRoot 'prompt.md'
$workflowDataPath = Join-Path $PSScriptRoot 'workflow-data.md'
"# Filter assignment`n`nAssess the assigned group." |
    Set-Content -LiteralPath $promptPath
"# Workflow data`n`nRecord one complete decision for every focus area." |
    Set-Content -LiteralPath $workflowDataPath
@{
    schemaVersion = 2
    phase = 'filter'
    resume = $false
    diagnosticsPath = Join-Path $PSScriptRoot 'worker-diagnostics.json'
    contextPath = $null
    groupId = $claimed.item.groupId
    manifestPath = $created.manifestPath
    documents = @(
        New-AssignmentDocument -Id 'prompt' -Path $promptPath
        New-AssignmentDocument -Id 'scope' -Path $manifest.scopePath
        New-AssignmentDocument -Id 'workflowData' -Path $workflowDataPath
        New-AssignmentDocument -Id 'focusAreaCatalog' -Path $manifest.catalogPath
        New-AssignmentDocument -Id 'overview' -Path $manifest.overviewPath
    )
} | ConvertTo-Json -Depth 5 | Set-Content -LiteralPath (Join-Path $PSScriptRoot 'assignment.json')

@{
    manifestPath = $created.manifestPath
    decisionPath = $claimed.item.decisionPath
    assignmentPath = Join-Path $PSScriptRoot 'assignment.json'
    catalogPath = $created.catalogPath
    groupId = $claimed.item.groupId
} | ConvertTo-Json -Depth 5
