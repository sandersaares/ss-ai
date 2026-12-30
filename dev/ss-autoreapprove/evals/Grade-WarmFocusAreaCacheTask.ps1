#Requires -Version 7.6

<#
.SYNOPSIS
Grades restoration from the evaluator-prepared focus-area cache.
#>

[CmdletBinding(PositionalBinding = $false)]
param([string]$WorkspacePath)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $true

function Read-WarmJson {
    [CmdletBinding(PositionalBinding = $false)]
    param([Parameter(Mandatory)][string]$Path)

    if (-not (Test-Path -LiteralPath $Path -PathType Leaf)) {
        throw "Required native JSON file is missing: $Path"
    }
    return Get-Content -LiteralPath $Path -Raw | ConvertFrom-Json -AsHashtable
}

function Assert-Warm {
    [CmdletBinding(PositionalBinding = $false)]
    param(
        [Parameter(Mandatory)][bool]$Condition,
        [Parameter(Mandatory)][string]$Message
    )

    if (-not $Condition) {
        throw $Message
    }
}

function Get-PublicationDigest {
    [CmdletBinding(PositionalBinding = $false)]
    param([Parameter(Mandatory)][string]$Root)

    $entries = [Collections.Generic.List[string]]::new()
    foreach ($file in @(Get-ChildItem -LiteralPath $Root -File -Recurse -Force |
            Sort-Object FullName)) {
        $relative = [IO.Path]::GetRelativePath($Root, $file.FullName).Replace('\', '/')
        $entries.Add("$relative=$((Get-FileHash -LiteralPath $file.FullName `
            -Algorithm SHA256).Hash.ToLowerInvariant())")
    }
    return [Convert]::ToHexString(
        [Security.Cryptography.SHA256]::HashData(
            [Text.Encoding]::UTF8.GetBytes(($entries -join "`n"))
        )
    ).ToLowerInvariant()
}

$workspace = if ($WorkspacePath) {
    [IO.Path]::GetFullPath($WorkspacePath)
} else {
    $env:WAZA_WORKSPACE_DIR
}
if ([string]::IsNullOrWhiteSpace($workspace) -or
    -not [IO.Directory]::Exists($workspace)) {
    throw 'Waza workspace is unavailable.'
}

. (Join-Path $PSScriptRoot 'lib\AutoreapproveDispatchEvidence.ps1')
$dispatchContext = Get-AutoreapproveDispatchContext
$utility = (Get-Command ss-ai -CommandType Application -ErrorAction Stop |
    Select-Object -First 1).Source

$cache = Join-Path $workspace 'focus-area-cache'
$session = Join-Path $workspace 'warm-session'
$generationPath = Join-Path $session 'focus-area-generation.json'
$generationRecords = @(
    Get-ChildItem -LiteralPath $workspace -File -Recurse `
        -Filter 'focus-area-generation.json' | Where-Object {
            $_.FullName -notlike (Join-Path $workspace 'cache-seed\*')
        }
)
Assert-Warm -Condition (
    Test-Path -LiteralPath $generationPath -PathType Leaf
) -Message 'The restored focus-area session is missing from .\warm-session.'
Assert-Warm -Condition ($generationRecords.Count -eq 1) `
    -Message 'The resumed workflow did not retain one restored focus-area session.'
Assert-Warm -Condition (
    [IO.Path]::GetFullPath($generationRecords[0].FullName) -ceq
        [IO.Path]::GetFullPath($generationPath)
) -Message 'The restored focus-area session is not .\warm-session.'
$validation = @(& $utility workflow validate-focus-area-artifacts `
        --session-state $session) -join [Environment]::NewLine |
    ConvertFrom-Json -AsHashtable
Assert-Warm -Condition ([string]$validation.status -ceq 'Valid') `
    -Message 'The restored focus-area artifacts are invalid.'

$generation = Read-WarmJson -Path $generationRecords[0].FullName
$publication = $generation.work.publication
Assert-Warm -Condition (
    [string]$publication.revisionId -cmatch '^c-[0-9a-f]{8}$' -and
    [string]$publication.relativeDir -cmatch '^fa/c-' -and
    @(Get-ChildItem -LiteralPath (Join-Path $session 'fa') -Directory |
        Where-Object Name -clike 'g-*').Count -eq 0
) -Message 'The resumed session regenerated focus areas instead of restoring the cache.'

$recordedCache = [IO.Path]::GetFullPath(
    [string]$generation.cacheConfig.cacheDirectory
)
Assert-Warm -Condition (
    [IO.Path]::GetFullPath($cache) -ceq $recordedCache
) -Message 'The restored generation is not bound to the prepared cache.'
$cacheCatalog = @(
    Get-ChildItem -LiteralPath (Join-Path $cache ([string]$generation.cacheKey)) `
        -File -Recurse -Filter 'catalog.json'
)
Assert-Warm -Condition ($cacheCatalog.Count -eq 1) `
    -Message 'The prepared cache lacks one published catalog.'
$publishedCatalogPath = [string]$validation.categoriesPath
$cachePublication = Split-Path -Parent $cacheCatalog[0].FullName
$restoredPublication = Split-Path -Parent $publishedCatalogPath
$cacheCatalogContent = Read-WarmJson -Path $cacheCatalog[0].FullName
$restoredCatalog = Read-WarmJson -Path $publishedCatalogPath
Assert-Warm -Condition (
    -not [string]::IsNullOrWhiteSpace([string]$restoredCatalog.publicationSha256) -and
    [string]$cacheCatalogContent.publicationSha256 -ceq
        [string]$restoredCatalog.publicationSha256 -and
    (Get-PublicationDigest -Root $cachePublication) -ceq
        (Get-PublicationDigest -Root $restoredPublication)
) -Message 'The restored publication differs from the prepared cache.'

$preparationDispatches = @($dispatchContext.tool_events | Where-Object {
    [string]$_.tool_name -match '(^|\.)task$' -and
    [string]$_.args.agent_type -ceq 'ss-review-prep'
})
Assert-Warm -Condition ($preparationDispatches.Count -eq 0) `
    -Message 'The cache hit dispatched focus-area preparation.'

Write-Output 'Warm focus-area cache restoration grading passed.'
