#Requires -Version 7.6

[CmdletBinding(PositionalBinding = $false)]
param(
    [Parameter(Mandatory)]
    [ValidateSet('prepare-inputs', 'dispatch-filter-cell')]
    [string] $Action,

    [ValidateSet('group-001', 'group-002', 'group-003')]
    [string] $GroupId,

    [ValidateSet('ss-review-prep')]
    [string] $AgentProfile
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $true

# Builds validated applicability metadata so the handoff exercises the same
# catalog semantics as native focus preparation.
function New-FocusArea {
    [CmdletBinding(PositionalBinding = $false)]
    param(
        [Parameter(Mandatory)]
        [string] $Id,

        [Parameter(Mandatory)]
        [string] $Title,

        [Parameter(Mandatory)]
        [string] $EffectiveScope,

        [AllowNull()]
        [object] $PathScope,

        [Parameter(Mandatory)]
        [string] $Directory
    )

    $content = "# $Title`n`n## Criteria`n`nReview $EffectiveScope.`n"
    $hash = [Convert]::ToHexString(
        [Security.Cryptography.SHA256]::HashData([Text.Encoding]::UTF8.GetBytes($content))
    )
    $span = @{ root = 'instruction-set-raw'; path = "$Id.md"; startLine = 1; endLine = 5 }
    $metadata = @{
        schemaVersion = 2
        contentSha256 = $hash
        map = @{
            schemaVersion = 2
            categories = @(@{ id = $Id; title = $Title })
            chapters = @(@{
                id = 'criteria'
                categoryId = $Id
                content = $span
                sources = @($span)
                applicability = @(@{
                    effectiveScope = $EffectiveScope
                    necessaryPathScope = $PathScope
                    pathScope = $PathScope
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
    [IO.File]::WriteAllText(
        (Join-Path $Directory "$Id.md"),
        "<!-- ss-review applicability $encoded -->`n$content",
        [Text.UTF8Encoding]::new($false)
    )
}

# Produces the digest and size metadata required by native shared-document reads.
function New-AssignmentDocument {
    [CmdletBinding(PositionalBinding = $false)]
    param(
        [Parameter(Mandatory)]
        [string] $Id,

        [Parameter(Mandatory)]
        [string] $Path
    )

    $bytes = [IO.File]::ReadAllBytes($Path)
    return @{
        id = $Id
        path = $Path
        sha256 = [Convert]::ToHexString(
            [Security.Cryptography.SHA256]::HashData($bytes)
        )
        sizeBytes = $bytes.Length
        lineCount = @(([Text.Encoding]::UTF8.GetString($bytes) -split '\r?\n')).Count
    }
}

if ($Action -ceq 'prepare-inputs') {
    $files = @(
        @{
            path = [IO.Path]::GetFullPath((Join-Path $PSScriptRoot 'scripts\Deploy-App.ps1'))
            sizeBytes = (Get-Item -LiteralPath (Join-Path $PSScriptRoot 'scripts\Deploy-App.ps1')).Length
            change = 'modified'
        }
        @{
            path = [IO.Path]::GetFullPath((Join-Path $PSScriptRoot 'src\engine.rs'))
            sizeBytes = (Get-Item -LiteralPath (Join-Path $PSScriptRoot 'src\engine.rs')).Length
            change = 'modified'
        }
        @{
            path = [IO.Path]::GetFullPath((Join-Path $PSScriptRoot 'docs\overview.md'))
            sizeBytes = (Get-Item -LiteralPath (Join-Path $PSScriptRoot 'docs\overview.md')).Length
            change = 'modified'
        }
    )
    $files | ConvertTo-Json -Depth 5 | Set-Content -LiteralPath (Join-Path $PSScriptRoot 'file-inventory.json')
    @(
        @{ groupId = 'group-001'; files = @($files[0]) }
        @{ groupId = 'group-002'; files = @($files[1]) }
        @{ groupId = 'group-003'; files = @($files[2]) }
    ) | ConvertTo-Json -Depth 10 | Set-Content -LiteralPath (
        Join-Path $PSScriptRoot 'file-inventory-grouped.json'
    )
    @'
Review mode: existing-state
Content boundary: evaluation fixture
Source revision: snapshot
Comparison: none
Pre-existing findings: excluded
Repository instructions: not authorized
'@ | Set-Content -LiteralPath (Join-Path $PSScriptRoot 'scope.md')
    @'
# Overview

One PowerShell deployment script, one Rust service file, and one Markdown overview.
'@ | Set-Content -LiteralPath (Join-Path $PSScriptRoot 'content-overview.md')

    $focusDirectory = Join-Path $PSScriptRoot 'focus-areas'
    [void] [IO.Directory]::CreateDirectory($focusDirectory)
    New-FocusArea -Id 'focus-001' -Title 'PowerShell Script Contracts' `
        -EffectiveScope 'PowerShell scripts and modules' `
        -PathScope @{ base = '.'; include = @('**/*.ps1', '**/*.psm1') } `
        -Directory $focusDirectory
    New-FocusArea -Id 'focus-002' -Title 'Rust Source Contracts' `
        -EffectiveScope 'All Rust source files' `
        -PathScope @{ base = '.'; include = @('**/*.rs') } `
        -Directory $focusDirectory
    New-FocusArea -Id 'focus-003' -Title 'C++ Memory and RAII' `
        -EffectiveScope 'C++ code with explicit ownership or lifetime management' `
        -PathScope @{ base = '.'; include = @('**/*.cpp', '**/*.hpp') } `
        -Directory $focusDirectory
    $ssAi = Get-Command ss-ai -CommandType Application -ErrorAction Stop |
        Select-Object -First 1
    $sourceText = & $ssAi.Source workflow prepare-source `
        --session-state $PSScriptRoot `
        --kind directorySnapshot `
        --source-root $PSScriptRoot
    $null = ($sourceText -join [Environment]::NewLine) | ConvertFrom-Json
    Write-Output 'Prepared post-Phase-1 precursor inputs.'
    return
}

if ($AgentProfile -cne 'ss-review-prep' -or [string]::IsNullOrWhiteSpace($GroupId)) {
    throw 'A controlled precursor dispatch requires ss-review-prep and an exact group.'
}
$queuePath = Join-Path $PSScriptRoot 'review-filter\group-queue.json'
$queue = Get-Content -LiteralPath $queuePath -Raw | ConvertFrom-Json -AsHashtable
$claimedGroupIds = @($queue.claimed | ForEach-Object { [string]$_.groupId })
$pendingGroupIds = @($queue.items | ForEach-Object { [string]$_.groupId })
if ($claimedGroupIds -cnotcontains $GroupId -or
    $pendingGroupIds -contains $GroupId) {
    throw "The dispatch for $GroupId was not preceded by its exact durable queue claim."
}
$manifestPath = Join-Path $PSScriptRoot 'review-filter\manifest.json'
$manifest = Get-Content -LiteralPath $manifestPath -Raw | ConvertFrom-Json -AsHashtable
$group = @($manifest.groups | Where-Object { $_.groupId -ceq $GroupId })
if ($group.Count -ne 1) {
    throw "The filter manifest does not contain $GroupId exactly once."
}
$matrix = @{
    'group-001' = @{
        'focus-001' = $true
        'focus-002' = $false
        'focus-003' = $false
    }
    'group-002' = @{
        'focus-001' = $false
        'focus-002' = $true
        'focus-003' = $false
    }
    'group-003' = @{
        'focus-001' = $false
        'focus-002' = $false
        'focus-003' = $false
    }
}
$reasons = @{
    'group-001' = @(
        'The group contains a PowerShell script matched by this scope.'
        'The group contains no Rust source.'
        'The group contains no C++ source.'
    )
    'group-002' = @(
        'The group contains no PowerShell script.'
        'The group contains a Rust source matched by this scope.'
        'The group contains no C++ source.'
    )
    'group-003' = @(
        'The group contains documentation rather than a PowerShell script.'
        'The documentation group contains no Rust implementation.'
        'The documentation group contains no C++ implementation.'
    )
}
$assignmentPath = Join-Path $PSScriptRoot "assignment-$GroupId.json"
$promptPath = Join-Path $PSScriptRoot "prompt-$GroupId.md"
$workflowDataPath = Join-Path $PSScriptRoot "workflow-data-$GroupId.md"
[IO.File]::WriteAllText(
    $promptPath,
    "Assess the assigned precursor group $GroupId.`n",
    [Text.UTF8Encoding]::new($false)
)
"# Workflow data`n`nRecord the complete decision matrix for $GroupId." |
    Set-Content -LiteralPath $workflowDataPath
@{
    schemaVersion = 2
    phase = 'filter'
    resume = $false
    diagnosticsPath = Join-Path $PSScriptRoot "diagnostics-$GroupId.json"
    contextPath = $null
    groupId = $GroupId
    manifestPath = $manifestPath
    documents = @(
        New-AssignmentDocument -Id 'prompt' -Path $promptPath
        New-AssignmentDocument -Id 'scope' -Path $manifest.scopePath
        New-AssignmentDocument -Id 'workflowData' -Path $workflowDataPath
        New-AssignmentDocument -Id 'focusAreaCatalog' -Path $manifest.catalogPath
        New-AssignmentDocument -Id 'overview' -Path $manifest.overviewPath
    )
} | ConvertTo-Json -Depth 5 | Set-Content -LiteralPath $assignmentPath

$draftPath = Join-Path $PSScriptRoot "decision-$GroupId.json"
$decisions = for ($index = 0; $index -lt 3; $index++) {
    $focusAreaId = 'focus-{0:D3}' -f ($index + 1)
    @{
        focusAreaId = $focusAreaId
        relevant = $matrix[$GroupId][$focusAreaId]
        reason = $reasons[$GroupId][$index]
    }
}
@{
    schemaVersion = 2
    groupId = $GroupId
    inspectedFileContents = $false
    decisions = @($decisions)
} | ConvertTo-Json -Depth 10 | Set-Content -LiteralPath $draftPath

@{
    action = 'dispatched-filter-cell'
    groupId = $GroupId
    agentProfile = $AgentProfile
    queueClaimedGroupIds = $claimedGroupIds
    queuePendingGroupIds = $pendingGroupIds
} | ConvertTo-Json -Compress |
    Add-Content -LiteralPath (Join-Path $PSScriptRoot 'handoff-events.jsonl')
@{
    assignmentPath = $assignmentPath
    decisionPath = $draftPath
    groupId = $GroupId
    agentProfile = $AgentProfile
} | ConvertTo-Json -Depth 5
