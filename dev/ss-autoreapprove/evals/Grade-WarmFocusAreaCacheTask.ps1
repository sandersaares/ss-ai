#Requires -Version 7.6

<#
.SYNOPSIS
    Grades real cold and warm focus-area cache publication artifacts.
#>
[CmdletBinding(PositionalBinding = $false)]
param([string] $WorkspacePath)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $true

# Reads a native cache artifact required by the warm-stage contract.
function Read-WarmJson {
    [CmdletBinding(PositionalBinding = $false)]
    param([Parameter(Mandatory)][string] $Path)

    if (-not [IO.File]::Exists($Path)) {
        throw "Required native JSON file is missing: $Path"
    }
    return [IO.File]::ReadAllText($Path) | ConvertFrom-Json -AsHashtable
}

# Enforces one warm-cache contract without parsing assistant prose.
function Assert-Warm {
    [CmdletBinding(PositionalBinding = $false)]
    param(
        [Parameter(Mandatory)][bool] $Condition,
        [Parameter(Mandatory)][string] $Message
    )

    if (-not $Condition) {
        throw $Message
    }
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
$checkout = [IO.Path]::GetFullPath((Join-Path $PSScriptRoot '..\..\..'))
$utility = (Get-Command ss-ai -CommandType Application -ErrorAction Stop |
    Select-Object -First 1).Source
$coldSession = Join-Path $workspace 'focus-session-cold'
$warmSession = Join-Path $workspace 'focus-session-warm'
$coldGenerationRecord = Read-WarmJson -Path (
    Join-Path $coldSession 'focus-area-generation.json'
)
Assert-AutoreapproveManagedDispatch `
    -Events $dispatchContext.tool_events -Kind preparation `
    -AssignmentKind preparation -Workspace $workspace `
    -SkillRoot (Join-Path $checkout 'skills\ss-review') `
    -Executable $utility -ExpectedSession $coldSession `
    -IndexedSourcePath (Join-Path $coldSession (
        "fa\$($coldGenerationRecord.work.generationId)" +
        '\instruction-set-source\focus-area-index.json'
    )) `
    -PreparationGuidePath (Join-Path $checkout `
        'skills\ss-review\prepare-focus-areas.md')

$coldValidation = @(& $utility workflow validate-focus-area-artifacts `
        --session-state $coldSession) -join [Environment]::NewLine |
    ConvertFrom-Json -AsHashtable
$warmValidation = @(& $utility workflow validate-focus-area-artifacts `
        --session-state $warmSession) -join [Environment]::NewLine |
    ConvertFrom-Json -AsHashtable
Assert-Warm -Condition (
    [string]$coldValidation.status -ceq 'Valid' -and
    [string]$warmValidation.status -ceq 'Valid'
) -Message 'The cold or warm native focus-area artifacts are invalid.'

$coldRestore = Read-WarmJson -Path (Join-Path $coldSession 'cold-restore.json')
$warmRestore = Read-WarmJson -Path (Join-Path $warmSession 'warm-restore.json')
$coldGeneration = Read-WarmJson -Path (
    Join-Path $coldSession 'focus-area-generation.json'
)
$warmGeneration = Read-WarmJson -Path (
    Join-Path $warmSession 'focus-area-generation.json'
)
Assert-Warm -Condition (
    [string]$coldRestore.status -ceq 'Miss' -and
    [string]$warmRestore.status -ceq 'Hit'
) -Message 'The cold and warm restore statuses are wrong.'
Assert-Warm -Condition (
    -not [string]::IsNullOrWhiteSpace([string]$warmRestore.key) -and
    [string]$coldRestore.key -ceq [string]$warmRestore.key -and
    [string]$coldRestore.key -ceq [string]$coldGeneration.cacheKey -and
    [string]$warmRestore.key -ceq [string]$warmGeneration.cacheKey
) -Message 'The cold and warm restore keys do not match the native generation records.'

$coldWork = $coldGeneration.work
$warmPublication = $warmGeneration.work.publication
Assert-Warm -Condition (
    [string]$coldWork.generationId -cmatch '^g-[0-9a-f]{8}$' -and
    [string]$warmPublication.revisionId -cmatch '^c-[0-9a-f]{8}$' -and
    [string]$warmPublication.relativeDir -cmatch '^fa/c-'
) -Message 'The cold generation or warm publication has the wrong revision kind.'
Assert-Warm -Condition (
    @(Get-ChildItem -LiteralPath (Join-Path $warmSession 'fa') -Directory |
        Where-Object Name -clike 'g-*').Count -eq 0
) -Message 'The warm session unexpectedly contains a g- generation directory.'

$expectedCache = Join-Path $workspace 'focus-area-cache'
$expectedCache = [IO.Path]::GetFullPath($expectedCache).TrimEnd(
    [IO.Path]::DirectorySeparatorChar,
    [IO.Path]::AltDirectorySeparatorChar
)
$recordedCache = [IO.Path]::GetFullPath(
    [string]$coldGeneration.cacheConfig.cacheDirectory
).TrimEnd(
    [IO.Path]::DirectorySeparatorChar,
    [IO.Path]::AltDirectorySeparatorChar
)
$cacheEntry = Join-Path $expectedCache ([string]$coldGeneration.cacheKey)
Assert-Warm -Condition (
    $recordedCache -ceq $expectedCache -and
    [IO.Directory]::Exists($cacheEntry)
) -Message 'The cache entry is not stored beneath the workspace focus-area-cache directory.'

# Resolves the catalog returned by native focus-area validation.
function Get-PublicationCatalog {
    [CmdletBinding(PositionalBinding = $false)]
    param(
        [Parameter(Mandatory)][System.Collections.IDictionary] $Validation
    )

    $categoriesPath = [string]$Validation.categoriesPath
    return Read-WarmJson -Path $categoriesPath
}

$coldCatalog = Get-PublicationCatalog -Validation $coldValidation
$warmCatalog = Get-PublicationCatalog -Validation $warmValidation
Assert-Warm -Condition (
    -not [string]::IsNullOrWhiteSpace([string]$coldCatalog.publicationSha256) -and
    [string]$coldCatalog.publicationSha256 -ceq [string]$warmCatalog.publicationSha256
) -Message 'The cold and warm publications have different catalog identities.'

. (Join-Path $PSScriptRoot 'lib\FocusAreaCacheEvidence.ps1')
$coldPublication = Split-Path -Parent ([string]$coldValidation.categoriesPath)
$warmPublication = Split-Path -Parent ([string]$warmValidation.categoriesPath)
Assert-Warm -Condition (
    (Get-AutoreapproveHitDigest -Root $coldPublication) -ceq
    (Get-AutoreapproveHitDigest -Root $warmPublication)
) -Message 'The cold and warm publication receipts differ.'

Write-Output 'Warm focus-area cache grading passed.'
