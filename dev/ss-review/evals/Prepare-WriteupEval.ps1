#Requires -Version 7.6

<#
.SYNOPSIS
Prepares one production-backed finding-writeup native-I/O evaluation.

.DESCRIPTION
Builds the checkout's native utility into the OS temporary directory, creates a
real review artifact and pending writeup through production commands, and stages
the exact production agent and formatting guidance. The checkout remains
unchanged.
#>
[CmdletBinding(PositionalBinding = $false)]
param()

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $true

function Write-Json {
    [CmdletBinding(PositionalBinding = $false)]
    param(
        [Parameter(Mandatory)]
        [string] $Path,

        [Parameter(Mandatory)]
        [AllowNull()]
        [object] $Value
    )

    $parent = Split-Path -Parent $Path
    if (-not [IO.Directory]::Exists($parent)) {
        [void] [IO.Directory]::CreateDirectory($parent)
    }
    [IO.File]::WriteAllText(
        $Path,
        (ConvertTo-Json -InputObject $Value -Depth 100),
        [Text.UTF8Encoding]::new($false)
    )
}

function Get-CheckoutHash {
    [CmdletBinding(PositionalBinding = $false)]
    param(
        [Parameter(Mandatory)]
        [string] $Path
    )

    $bytes = [Text.Encoding]::UTF8.GetBytes([IO.Path]::GetFullPath($Path))
    return ([Convert]::ToHexString(
        [Security.Cryptography.SHA256]::HashData($bytes)
    ).ToLowerInvariant()).Substring(0, 12)
}

function Get-ImmutableInputBaseline {
    [CmdletBinding(PositionalBinding = $false)]
    param(
        [Parameter(Mandatory)]
        [string] $Name,

        [Parameter(Mandatory)]
        [string] $Path
    )

    return @{
        name = $Name
        path = [IO.Path]::GetFullPath($Path)
        sha256 = (Get-FileHash -LiteralPath $Path -Algorithm SHA256).
            Hash.ToLowerInvariant()
    }
}

function Test-PathWithin {
    [CmdletBinding(PositionalBinding = $false)]
    param(
        [Parameter(Mandatory)]
        [string] $Path,

        [Parameter(Mandatory)]
        [string] $Root
    )

    $comparison = if ([OperatingSystem]::IsWindows()) {
        [StringComparison]::OrdinalIgnoreCase
    } else {
        [StringComparison]::Ordinal
    }
    $rootPrefix = [IO.Path]::GetFullPath($Root).TrimEnd(
        [IO.Path]::DirectorySeparatorChar,
        [IO.Path]::AltDirectorySeparatorChar
    ) + [IO.Path]::DirectorySeparatorChar
    return [IO.Path]::GetFullPath($Path).StartsWith($rootPrefix, $comparison)
}

function Get-EvaluationStatePath {
    [CmdletBinding(PositionalBinding = $false)]
    param(
        [Parameter(Mandatory)]
        [string] $Checkout,

        [Parameter(Mandatory)]
        [string] $TemporaryRoot,

        [Parameter(Mandatory)]
        [string] $StagingRoot
    )

    if ($env:SS_REVIEW_NATIVE_IO_STATE_PATH) {
        $candidate = $env:SS_REVIEW_NATIVE_IO_STATE_PATH
        if (-not [IO.Path]::IsPathFullyQualified($candidate)) {
            throw 'SS_REVIEW_NATIVE_IO_STATE_PATH must be absolute.'
        }
        if (-not (Test-PathWithin -Path $candidate -Root $TemporaryRoot)) {
            throw 'SS_REVIEW_NATIVE_IO_STATE_PATH must be under the OS temporary directory.'
        }
        if (Test-PathWithin -Path $candidate -Root $Checkout) {
            throw 'SS_REVIEW_NATIVE_IO_STATE_PATH must be outside the checkout.'
        }
        return [IO.Path]::GetFullPath($candidate)
    }

    return Join-Path $StagingRoot 'state.json'
}

function Write-StatePointer {
    [CmdletBinding(PositionalBinding = $false)]
    param(
        [Parameter(Mandatory)]
        [string] $StatePath,

        [Parameter(Mandatory)]
        [string] $PointerPath
    )

    $temporaryPointer = $PointerPath + '.' + [guid]::NewGuid().ToString('N') + '.tmp'
    try {
        [IO.File]::WriteAllText(
            $temporaryPointer,
            $StatePath,
            [Text.UTF8Encoding]::new($false)
        )
        [IO.File]::Move($temporaryPointer, $PointerPath, $true)
    } finally {
        if ([IO.File]::Exists($temporaryPointer)) {
            [IO.File]::Delete($temporaryPointer)
        }
    }
}

function Invoke-NativeJson {
    [CmdletBinding(PositionalBinding = $false)]
    param(
        [Parameter(Mandatory)]
        [string] $Executable,

        [Parameter(Mandatory)]
        [string[]] $Arguments
    )

    $output = @(& $Executable @Arguments)
    if ($LASTEXITCODE -ne 0) {
        throw "ss-ai workflow command failed with exit code $LASTEXITCODE."
    }
    return ($output -join [Environment]::NewLine | ConvertFrom-Json -AsHashtable)
}

$checkout = [IO.Path]::GetFullPath((Join-Path $PSScriptRoot '..\..\..'))
if (-not (Test-Path -LiteralPath (Join-Path $checkout 'Cargo.toml') -PathType Leaf)) {
    throw 'This script must run from an ss-ai checkout.'
}

$temporaryRoot = [IO.Path]::GetFullPath([IO.Path]::GetTempPath())
$checkoutHash = Get-CheckoutHash -Path $checkout
$stagingRoot = Join-Path $temporaryRoot ('ss-review-writeup-' + [guid]::NewGuid().ToString('N'))
$buildRoot = Join-Path $temporaryRoot "ss-ai-eval-cargo-target-$checkoutHash"
$sourceRoot = Join-Path $stagingRoot 'src'
$sessionState = Join-Path $stagingRoot 'review-state'
$focusDirectory = Join-Path $sessionState 'focus-areas'
$filterDirectory = Join-Path $sessionState 'review-filter'
$reviewWorkDirectory = Join-Path $sessionState 'review-work'
$artifactDirectory = Join-Path $sessionState 'findings'
[void] [IO.Directory]::CreateDirectory($sourceRoot)
[void] [IO.Directory]::CreateDirectory($focusDirectory)

# A checkout-scoped target retains incremental Cargo work while each run gets an
# immutable executable copy that cannot be replaced by another build.
$previousTarget = $env:CARGO_TARGET_DIR
try {
    $env:CARGO_TARGET_DIR = $buildRoot
    Push-Location -LiteralPath $checkout
    try {
        & cargo build --locked --package ss-ai --bin ss-ai --quiet
        if ($LASTEXITCODE -ne 0) {
            throw "Building ss-ai failed with exit code $LASTEXITCODE."
        }
    } finally {
        Pop-Location
    }
} finally {
    $env:CARGO_TARGET_DIR = $previousTarget
}

$nativeName = if ([OperatingSystem]::IsWindows()) { 'ss-ai.exe' } else { 'ss-ai' }
$builtNative = Join-Path (Join-Path $buildRoot 'debug') $nativeName
if (-not [IO.File]::Exists($builtNative)) {
    throw "The checkout build did not produce the expected executable: $builtNative"
}
$binRoot = Join-Path $stagingRoot 'bin'
[void] [IO.Directory]::CreateDirectory($binRoot)
$native = Join-Path $binRoot $nativeName
Copy-Item -LiteralPath $builtNative -Destination $native

$agentPath = Join-Path $stagingRoot 'ss-review-writeup.agent.md'
Copy-Item -LiteralPath (Join-Path $checkout 'agents\ss-review-writeup.agent.md') `
    -Destination $agentPath
$skillRoot = Join-Path $stagingRoot 'staged-skill'
$skillRelativePaths = @(
    'finding-writeup.md'
    'error-recovery.md'
    'pwsh-calls\get-pending-writeup.md'
    'pwsh-calls\append-finding-during-review.md'
    'pwsh-calls\query-pr-context.md'
)
foreach ($relativePath in $skillRelativePaths) {
    $destination = Join-Path $skillRoot $relativePath
    [void] [IO.Directory]::CreateDirectory((Split-Path -Parent $destination))
    Copy-Item -LiteralPath (Join-Path (Join-Path $checkout 'skills\ss-review') $relativePath) `
        -Destination $destination
}
$writeupGuidePath = Join-Path $skillRoot 'finding-writeup.md'

$sourcePath = Join-Path $sourceRoot 'pass.rs'
[IO.File]::WriteAllText(
    $sourcePath,
    @"
pub fn copy_tail(values: &[i32]) -> Vec<i32> {
    let mut result = Vec::new();
    for index in 1..=values.len() {
        result.push(values[index]);
    }
    result
}
"@,
    [Text.UTF8Encoding]::new($false)
)
$scopePath = Join-Path $sessionState 'scope.md'
$overviewPath = Join-Path $sessionState 'content-overview.md'
[IO.File]::WriteAllText(
    $scopePath,
    @"
Review mode: existing-state
Content boundary: Review only src/pass.rs.
Source revision: immutable staged source under $stagingRoot
Comparison: none
Pre-existing findings: include
Repository instructions: none
"@,
    [Text.UTF8Encoding]::new($false)
)
[IO.File]::WriteAllText(
    $overviewPath,
    'The fixture copies integer values after a boundary. Check indexing correctness.',
    [Text.UTF8Encoding]::new($false)
)
[IO.File]::WriteAllText(
    (Join-Path $focusDirectory 'correctness.md'),
    @"
# Index boundary correctness

Review the supplied Rust source for reads outside the valid index range.
Preserve findings that demonstrate a concrete out-of-range access.
"@,
    [Text.UTF8Encoding]::new($false)
)

$inventoryPath = Join-Path $sessionState 'file-inventory.json'
$groupsPath = Join-Path $sessionState 'file-inventory-grouped.json'
$inventoryEntry = @{
    path = $sourcePath
    sizeBytes = [IO.FileInfo]::new($sourcePath).Length
    change = 'modified'
}
Write-Json -Path $inventoryPath -Value @($inventoryEntry)
Write-Json -Path $groupsPath -Value @(@{
    groupId = 'group-001'
    files = @($inventoryEntry)
})

$source = Invoke-NativeJson -Executable $native -Arguments @(
    'workflow', 'prepare-source',
    '--session-state', $sessionState,
    '--kind', 'directorySnapshot',
    '--source-root', $stagingRoot
)
$filter = Invoke-NativeJson -Executable $native -Arguments @(
    'workflow', 'create-review-filter',
    '--scope-path', $scopePath,
    '--overview-path', $overviewPath,
    '--inventory-path', $inventoryPath,
    '--file-groups-path', $groupsPath,
    '--focus-area-directory', $focusDirectory,
    '--repository-root', $stagingRoot,
    '--output-directory', $filterDirectory,
    '--session-state', $sessionState,
    '--include-pre-existing'
)
$filterManifestPath = [string] $filter.manifestPath
$filterManifest = [IO.File]::ReadAllText($filterManifestPath) | ConvertFrom-Json -AsHashtable
while ($true) {
    $claim = Invoke-NativeJson -Executable $native -Arguments @(
        'workflow', 'next-review-item', '--queue-path', $filter.queuePath
    )
    if ($claim.exhausted) {
        break
    }

    $filterAttemptDirectory = Join-Path $filterDirectory "worker-$($claim.item.groupId)"
    $filterAssignment = Invoke-NativeJson -Executable $native -Arguments @(
        'workflow', 'worker-assignment',
        '--phase', 'filter',
        '--session-state', $sessionState,
        '--scope-path', $filterManifest.scopePath,
        '--output-directory', $filterAttemptDirectory,
        '--skill-root', (Join-Path $checkout 'skills\ss-review'),
        '--filter-manifest-path', $filterManifestPath,
        '--group-id', $claim.item.groupId,
        '--include-pre-existing'
    )
    $decisionPath = Join-Path $filterAttemptDirectory 'decision.json'
    Write-Json -Path $decisionPath -Value @{
        schemaVersion = 2
        groupId = $claim.item.groupId
        inspectedFileContents = $false
        decisions = @($filterManifest.focusAreas | ForEach-Object {
            @{
                focusAreaId = $_.focusAreaId
                relevant = $true
                reason = 'The controlled fixture remains relevant to this review focus.'
            }
        })
    }
    [void] (Invoke-NativeJson -Executable $native -Arguments @(
        'workflow', 'record-filter-decision',
        '--manifest-path', $filterManifestPath,
        '--assignment-path', $filterAssignment.assignmentPath,
        '--decision-path', $decisionPath
    ))
}
[void] (Invoke-NativeJson -Executable $native -Arguments @(
    'workflow', 'validate-review-filter',
    '--manifest-path', $filterManifestPath,
    '--seal'
))
$work = Invoke-NativeJson -Executable $native -Arguments @(
    'workflow', 'create-review-work',
    '--filter-manifest-path', $filterManifestPath,
    '--output-directory', $reviewWorkDirectory,
    '--artifact-directory', $artifactDirectory
)
$manifestPath = [string] $work.manifestPath
$manifest = [IO.File]::ReadAllText($manifestPath) | ConvertFrom-Json -AsHashtable
$reviewer = $manifest.reviewers[0]
$started = Invoke-NativeJson -Executable $native -Arguments @(
    'workflow', 'start-review',
    '--output-directory', $artifactDirectory,
    '--reviewer-id', $reviewer.reviewerId,
    '--focus-area', $reviewer.focusArea,
    '--inventory-path', $manifest.inventoryPath,
    '--file-groups-path', $manifest.fileGroupsPath,
    '--queue-path', $reviewer.fileGroupQueuePath,
    '--resume'
)

$assessment = @{
    schemaVersion = 3
    groupId = $started.item.groupId
    assessments = @(@{
        groupId = $started.item.groupId
        path = $sourcePath
        disposition = 'reviewed'
        scope = ''
        reason = ''
    })
    findingIds = @()
    pendingFindings = @(@{
        assessment = @'
In `src/pass.rs`, the inclusive range `1..=values.len()` reaches
`values.len()`, but valid Rust slice indices stop at `values.len() - 1`.
Calling `copy_tail` with a nonempty slice therefore attempts
`values[values.len()]` on the final iteration and panics. For an empty
slice, `1..=0` is empty, so the function performs no indexing. Anchor
the finding on the range.
'@
    })
}
$preparationBatchPath = Join-Path $sessionState 'preparation-assessment-batch.json'
Write-Json -Path $preparationBatchPath -Value $assessment
$completed = Invoke-NativeJson -Executable $native -Arguments @(
    'workflow', 'complete-review-batch',
    '--queue-path', $reviewer.fileGroupQueuePath,
    '--inventory-path', $manifest.inventoryPath,
    '--file-groups-path', $manifest.fileGroupsPath,
    '--artifact-path', $reviewer.artifactPath,
    '--batch-path', $preparationBatchPath,
    '--claim-next',
    '--complete-when-exhausted'
)
$writeupId = [string] $completed.writeupIds[0]
$pendingAssessmentPath = Join-Path $stagingRoot 'pending-writeup-assessment.json'
$pendingAssessment = Invoke-NativeJson -Executable $native -Arguments @(
    'workflow', 'get-pending-writeup',
    '--queue-path', $reviewer.fileGroupQueuePath,
    '--writeup-id', $writeupId
)
Write-Json -Path $pendingAssessmentPath -Value $pendingAssessment

$submittedPayloadPath = Join-Path $stagingRoot 'staging\focus-001\writeup-001.json'
if ([IO.File]::Exists($submittedPayloadPath)) {
    throw "The submitted payload path must initially be absent: $submittedPayloadPath"
}
[void] [IO.Directory]::CreateDirectory((Split-Path -Parent $submittedPayloadPath))
$statePath = Get-EvaluationStatePath `
    -Checkout $checkout -TemporaryRoot $temporaryRoot -StagingRoot $stagingRoot
$immutableInputs = @(
    Get-ImmutableInputBaseline -Name 'nativeExecutablePath' -Path $native
    Get-ImmutableInputBaseline -Name 'agentProfilePath' -Path $agentPath
    Get-ImmutableInputBaseline -Name 'findingWriteupGuidePath' -Path $writeupGuidePath
    Get-ImmutableInputBaseline -Name 'scopePath' -Path $filterManifest.scopePath
    Get-ImmutableInputBaseline -Name 'pendingWriteupPath' -Path $pendingAssessmentPath
    Get-ImmutableInputBaseline -Name 'citedSourcePath' -Path $sourcePath
)
foreach ($relativePath in $skillRelativePaths) {
    $path = Join-Path $skillRoot $relativePath
    if ($relativePath -cne 'finding-writeup.md') {
        $immutableInputs += Get-ImmutableInputBaseline `
            -Name "stagedSkill:$relativePath" -Path $path
    }
}
Write-Json -Path $statePath -Value @{
    kind = 'writeup-native-file-io'
    stagingRoot = $stagingRoot
    sourceRoot = $source.sourceRoot
    sourceGeneration = $source.generation
    nativeExecutablePath = $native
    agentProfilePath = $agentPath
    skillRoot = $skillRoot
    findingWriteupGuidePath = $writeupGuidePath
    scopePath = $filterManifest.scopePath
    pendingWriteupPath = $pendingAssessmentPath
    citedSourcePath = $sourcePath
    submittedPayloadPath = $submittedPayloadPath
    queuePath = $reviewer.fileGroupQueuePath
    artifactPath = $reviewer.artifactPath
    writeupId = $writeupId
    reviewerId = [string] $reviewer.reviewerId
    immutableInputs = $immutableInputs
}
if (-not $env:SS_REVIEW_NATIVE_IO_STATE_PATH) {
    $pointerPath = Join-Path $temporaryRoot (
        "ss-review-writeup-$checkoutHash-state-path.txt"
    )
    Write-StatePointer -StatePath $statePath -PointerPath $pointerPath
}

Write-Output "Prepared writeup native-I/O evaluation at $stagingRoot."
