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

# Resolves the skill independently of fixture placement because Waza may copy this
# script outside the repository while ss-ai still runs from the checkout or installation.
function Resolve-ReviewSkillRoot {
    [CmdletBinding(PositionalBinding = $false)]
    param(
        [Parameter(Mandatory)]
        [string] $SsAiPath
    )

    $searchRoots = @(
        $PSScriptRoot
        Split-Path -Parent $SsAiPath
    )
    foreach ($searchRoot in $searchRoots) {
        $directory = [IO.DirectoryInfo]::new([IO.Path]::GetFullPath($searchRoot))
        while ($null -ne $directory) {
            $skillRoot = Join-Path $directory.FullName 'skills\ss-review'
            $skillMarker = Join-Path $skillRoot 'SKILL.md'
            if (Test-Path -LiteralPath $skillMarker -PathType Leaf) {
                return (Resolve-Path -LiteralPath $skillRoot).Path
            }

            $directory = $directory.Parent
        }
    }

    $installedSkillRoot = Join-Path $HOME '.copilot\skills\ss-review'
    $installedSkillMarker = Join-Path $installedSkillRoot 'SKILL.md'
    if (Test-Path -LiteralPath $installedSkillMarker -PathType Leaf) {
        return (Resolve-Path -LiteralPath $installedSkillRoot).Path
    }

    throw 'Could not locate the ss-review skill root from the fixture, ss-ai executable, or $HOME installation.'
}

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
$skillRoot = Resolve-ReviewSkillRoot -SsAiPath $ssAi.Source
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
$preparedText = & $ssAi.Source workflow prepare-filter-workers `
    --manifest-path $created.manifestPath `
    --session-state $PSScriptRoot `
    --skill-root $skillRoot `
    --count 1
$prepared = ($preparedText -join [Environment]::NewLine) | ConvertFrom-Json -AsHashtable
$item = @($prepared.items)[0]
if ($item.groupId -cne $scenario.groupId) {
    throw 'The prepared assignment is not bound to the scenario group.'
}
$assignment = Get-Content -LiteralPath $item.assignmentPath -Raw |
    ConvertFrom-Json -AsHashtable
@{
    manifestPath = $created.manifestPath
    draftPath = $assignment.outputPath
    attemptPath = $item.attemptPath
    assignmentPath = $item.assignmentPath
    catalogPath = $created.catalogPath
    groupId = $item.groupId
} | ConvertTo-Json -Depth 5
