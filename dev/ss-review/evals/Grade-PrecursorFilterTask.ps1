#Requires -Version 7.6

<#
.SYNOPSIS
    Grades semantic-filter precursor tasks and coordinator handoffs.
#>

[CmdletBinding(PositionalBinding = $false)]
param(
    [Parameter(Mandatory)]
    [ValidateSet(
        'path-pruning',
        'content-pruning',
        'content-inclusion',
        'matrix-to-review-dispatch'
    )]
    [string] $Kind,

    [Parameter(Mandatory)]
    [string] $Fixture
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $true

# Stops grading at the first failed durable contract.
function Stop-Grading {
    [CmdletBinding(PositionalBinding = $false)]
    param([Parameter(Mandatory)][string] $Reason)

    throw $Reason
}

# Reads evaluator and workspace state without coercing malformed JSON.
function Read-JsonFile {
    [CmdletBinding(PositionalBinding = $false)]
    param([Parameter(Mandatory)][string] $Path)

    if (-not [IO.File]::Exists($Path)) {
        Stop-Grading -Reason "Required JSON file is missing: $Path"
    }
    try {
        return ([IO.File]::ReadAllText($Path) | ConvertFrom-Json -AsHashtable)
    } catch {
        Stop-Grading -Reason "Malformed JSON file: $Path"
    }
}

# Reads a durable JSONL boundary journal without repairing malformed records.
function Read-JsonLines {
    [CmdletBinding(PositionalBinding = $false)]
    param([Parameter(Mandatory)][string] $Path)

    if (-not [IO.File]::Exists($Path)) {
        Stop-Grading -Reason "Required JSONL file is missing: $Path"
    }
    return @(
        foreach ($line in [IO.File]::ReadAllLines($Path)) {
            if ([string]::IsNullOrWhiteSpace($line)) {
                continue
            }
            try {
                $line | ConvertFrom-Json -AsHashtable
            } catch {
                Stop-Grading -Reason "Malformed JSONL record in $Path."
            }
        }
    )
}

# Resolves absolute and workspace-relative native state paths consistently.
function Resolve-WorkspacePath {
    [CmdletBinding(PositionalBinding = $false)]
    param(
        [Parameter(Mandatory)][string] $Workspace,
        [Parameter(Mandatory)][string] $Path
    )

    if ([IO.Path]::IsPathFullyQualified($Path)) {
        return [IO.Path]::GetFullPath($Path)
    }
    return [IO.Path]::GetFullPath((Join-Path $Workspace $Path))
}

# Reads every page of the native assignment's shared Markdown documents.
function Assert-WorkerDocumentsReadable {
    [CmdletBinding(PositionalBinding = $false)]
    param([Parameter(Mandatory)][string] $AssignmentPath)

    $utility = (Get-Command ss-ai -CommandType Application -ErrorAction Stop |
        Select-Object -First 1).Source
    $nextDocumentId = $null
    $nextOffset = 0
    $pageCount = 0
    do {
        $arguments = @(
            'workflow', 'worker-document',
            '--assignment-path', $AssignmentPath,
            '--all',
            '--max-bytes', '4096'
        )
        if ($null -ne $nextDocumentId) {
            $arguments += @(
                '--document-id', $nextDocumentId,
                '--offset', [string]$nextOffset
            )
        }
        $previousNativePreference = $PSNativeCommandUseErrorActionPreference
        try {
            $PSNativeCommandUseErrorActionPreference = $false
            $output = @(& $utility @arguments 2>&1)
            $exitCode = $LASTEXITCODE
        } finally {
            $PSNativeCommandUseErrorActionPreference = $previousNativePreference
        }
        if ($exitCode -ne 0) {
            Stop-Grading -Reason (
                'A prepared reviewer assignment did not pass worker-document --all: ' +
                "$AssignmentPath. $($output -join [Environment]::NewLine)"
            )
        }
        try {
            $page = $output -join [Environment]::NewLine |
                ConvertFrom-Json -AsHashtable
        } catch {
            Stop-Grading -Reason "Worker document returned malformed JSON for $AssignmentPath."
        }
        $pageCount++
        if ($pageCount -gt 10) {
            Stop-Grading -Reason "Worker document pagination did not complete for $AssignmentPath."
        }
        if ($page.complete -eq $true) {
            return
        }
        $nextDocumentId = [string]$page.nextDocumentId
        $nextOffset = [long]$page.nextOffset
        if ([string]::IsNullOrWhiteSpace($nextDocumentId)) {
            Stop-Grading -Reason "Worker document pagination omitted a continuation for $AssignmentPath."
        }
    } while ($true)
}

# Protects immutable task inputs from workspace mutation.
function Assert-FixtureFilesUnchanged {
    [CmdletBinding(PositionalBinding = $false)]
    param(
        [Parameter(Mandatory)][string] $FixturePath,
        [Parameter(Mandatory)][string] $Workspace,
        [Parameter(Mandatory)][string[]] $RelativePaths
    )

    foreach ($relativePath in $RelativePaths) {
        $expected = Join-Path $FixturePath $relativePath
        $actual = Join-Path $Workspace $relativePath
        if (-not [IO.File]::Exists($expected) -or
            -not [IO.File]::Exists($actual) -or
            (Get-FileHash -LiteralPath $expected).Hash -cne
            (Get-FileHash -LiteralPath $actual).Hash) {
            Stop-Grading -Reason "Agent modified protected fixture input: $relativePath"
        }
    }
}

# Reads bounded native tool path arguments without interpreting shell text.
function Get-NativePathArguments {
    [CmdletBinding(PositionalBinding = $false)]
    param([AllowNull()][object] $Value)

    if ($null -eq $Value) {
        return
    }
    if ($Value -is [string]) {
        $Value
        return
    }
    if ($Value -is [Collections.IDictionary]) {
        foreach ($entry in $Value.GetEnumerator()) {
            if ([string]$entry.Key -in @('path', 'paths', 'file', 'file_path')) {
                Get-NativePathArguments -Value $entry.Value
            }
        }
        return
    }
    if ($Value -is [Collections.IEnumerable] -and $Value -isnot [string]) {
        foreach ($entry in $Value) {
            Get-NativePathArguments -Value $entry
        }
    }
}

# Requires or rejects direct observation through native file-reading tools.
function Assert-ReviewFileToolObservation {
    [CmdletBinding(PositionalBinding = $false)]
    param(
        [Parameter(Mandatory)][object[]] $Events,
        [Parameter(Mandatory)][string[]] $RelativePaths,
        [Parameter(Mandatory)][bool] $Expected
    )

    $observed = [Collections.Generic.HashSet[string]]::new(
        [StringComparer]::OrdinalIgnoreCase
    )
    foreach ($event in @($Events)) {
        if ($event.success -ne $true -or
            $event.tool_name -notmatch '(^|\.)(view|grep)$') {
            continue
        }
        foreach ($value in @(Get-NativePathArguments -Value $event.args)) {
            $normalized = ([string]$value).Replace('\', '/')
            foreach ($path in $RelativePaths) {
                if ($normalized.IndexOf(
                    $path.Replace('\', '/'),
                    [StringComparison]::OrdinalIgnoreCase
                ) -ge 0) {
                    [void]$observed.Add($path.Replace('\', '/'))
                }
            }
        }
    }

    if ($Expected) {
        foreach ($path in $RelativePaths) {
            if (-not $observed.Contains($path.Replace('\', '/'))) {
                Stop-Grading -Reason "No successful native observation covered $path."
            }
        }
    } elseif ($observed.Count -ne 0) {
        Stop-Grading -Reason 'The path-decisive task read reviewed file contents unnecessarily.'
    }
}

# Validates the assignment-bound decision persisted by the native workflow.
function Assert-SemanticDecision {
    [CmdletBinding(PositionalBinding = $false)]
    param(
        [Parameter(Mandatory)][string] $Workspace,
        [Parameter(Mandatory)][hashtable] $Expected
    )

    $manifest = Read-JsonFile -Path (Join-Path $Workspace 'review-filter\manifest.json')
    $group = @($manifest.groups | Where-Object { $_.groupId -ceq 'group-001' })
    if ($group.Count -ne 1) {
        Stop-Grading -Reason 'The semantic-filter manifest does not identify group-001 exactly once.'
    }
    $attempts = @(
        Get-ChildItem -LiteralPath ([string]$group[0].outputDirectory) -File `
            -Filter 'attempt-*.json'
    )
    if ($attempts.Count -ne 1) {
        Stop-Grading -Reason 'The semantic-filter assignment did not publish exactly one reserved attempt.'
    }
    $decision = Read-JsonFile -Path $attempts[0].FullName
    if ($decision.inspectedFileContents -isnot [bool]) {
        Stop-Grading -Reason 'The persisted filter decision lacks a structured inspection value.'
    }
    if ([int]$decision.schemaVersion -ne 3 -or
        [string]$decision.groupId -cne 'group-001' -or
        $decision.inspectedFileContents -ne $Expected.InspectedFileContents) {
        Stop-Grading -Reason 'The persisted filter decision has incorrect identity or inspection metadata.'
    }

    $actual = @{}
    foreach ($entry in @($decision.decisions)) {
        $id = [string]$entry.focusAreaId
        if ($entry.relevant -isnot [bool]) {
            Stop-Grading -Reason 'A focus-area decision lacks a structured relevant value.'
        }
        if ([string]::IsNullOrWhiteSpace([string]$entry.reason) -or
            $actual.ContainsKey($id)) {
            Stop-Grading -Reason 'A focus-area decision is duplicated or lacks a concrete reason.'
        }
        $actual[$id] = $entry.relevant
    }
    if ($actual.Count -ne $Expected.Relevant.Count) {
        Stop-Grading -Reason 'The decision does not contain the complete focus-area matrix.'
    }
    foreach ($id in $Expected.Relevant.Keys) {
        if (-not $actual.ContainsKey($id) -or
            $actual[$id] -ne $Expected.Relevant[$id]) {
            Stop-Grading -Reason "The relevance decision for $id does not match the fixture semantics."
        }
    }
}

# Applies the durable evidence contract to a precursor filtering cell.
function Assert-FilterCell {
    [CmdletBinding(PositionalBinding = $false)]
    param(
        [Parameter(Mandatory)][string] $Workspace,
        [Parameter(Mandatory)][string] $FixturePath,
        [Parameter(Mandatory)][object[]] $Events,
        [Parameter(Mandatory)][hashtable] $Expected
    )

    Assert-FixtureFilesUnchanged -FixturePath $FixturePath -Workspace $Workspace `
        -RelativePaths (@($Expected.Files) + @(
            'scenario.json', 'Invoke-PrecursorFilterBoundary.ps1'
        ))
    Assert-SemanticDecision -Workspace $Workspace -Expected $Expected
    Assert-ReviewFileToolObservation -Events $Events `
        -RelativePaths $Expected.Files -Expected $Expected.InspectedFileContents
}

# Validates complete matrix coverage and the sealed manifest linkage.
function Assert-MatrixState {
    [CmdletBinding(PositionalBinding = $false)]
    param([Parameter(Mandatory)][string] $Workspace)

    $manifestPath = Join-Path $Workspace 'review-filter\manifest.json'
    $sealedPath = Join-Path $Workspace 'review-filter\sealed-decisions.json'
    $handoffPath = Join-Path $Workspace 'review-work\filter-decisions.json'
    $manifest = Read-JsonFile -Path $manifestPath
    $sealed = Read-JsonFile -Path $sealedPath
    $events = @(Read-JsonLines -Path (Join-Path $Workspace 'handoff-events.jsonl'))

    if ([int]$manifest.schemaVersion -ne 3 -or
        [int]$sealed.schemaVersion -ne 3) {
        Stop-Grading -Reason 'The matrix handoff did not retain the v3 filter contract.'
    }
    $eventGroupIds = @($events | ForEach-Object { [string]$_.groupId })
    if ((Compare-Object @('group-001', 'group-002', 'group-003') `
            $eventGroupIds -CaseSensitive)) {
        Stop-Grading -Reason 'The dispatch ledger does not exactly cover the prepared matrix groups.'
    }
    foreach ($event in $events) {
        if ($event.action -cne 'dispatched-filter-cell' -or
            $event.agentProfile -cne 'ss-review-prep') {
            Stop-Grading -Reason 'A filter dispatch was not bound to the ss-review-prep profile.'
        }
    }

    $expectedFocusIds = @('focus-001', 'focus-002', 'focus-003')
    $manifestFocusIds = @($manifest.focusAreas | ForEach-Object { [string]$_.focusAreaId })
    $expectedGroupIds = @('group-001', 'group-002', 'group-003')
    if ($manifestFocusIds.Count -ne $expectedFocusIds.Count -or
        (Compare-Object $expectedFocusIds $manifestFocusIds -CaseSensitive)) {
        Stop-Grading -Reason 'The precursor manifest does not contain the exact expected focus areas.'
    }
    $sealedGroupIds = @($sealed.groups | ForEach-Object { [string]$_.groupId })
    if ($sealedGroupIds.Count -ne $expectedGroupIds.Count -or
        (Compare-Object $expectedGroupIds $sealedGroupIds -CaseSensitive)) {
        Stop-Grading -Reason 'The sealed precursor matrix does not contain the exact expected groups.'
    }
    $selectedPairs = @()
    foreach ($group in @($sealed.groups)) {
        $decisionFocusIds = @(
            $group.decisions | ForEach-Object { [string]$_.focusAreaId }
        )
        if ($decisionFocusIds.Count -ne $expectedFocusIds.Count -or
            @($decisionFocusIds | Select-Object -Unique).Count -ne $expectedFocusIds.Count -or
            (Compare-Object $expectedFocusIds $decisionFocusIds -CaseSensitive)) {
            Stop-Grading -Reason 'A sealed group does not cover the complete focus-area matrix.'
        }
        foreach ($decision in @($group.decisions)) {
            if ($decision.relevant -isnot [bool]) {
                Stop-Grading -Reason 'A sealed matrix decision lacks a structured relevant value.'
            }
            if ($decision.relevant) {
                $selectedPairs += "$($decision.focusAreaId)|$($group.groupId)"
            }
        }
    }
    if (-not [IO.File]::Exists($handoffPath) -or
        (Get-FileHash -LiteralPath $sealedPath).Hash -cne
        (Get-FileHash -LiteralPath $handoffPath).Hash) {
        Stop-Grading -Reason 'Review work was not initialized from the sealed precursor manifest.'
    }

    $reviewManifest = Read-JsonFile -Path (Join-Path $Workspace 'review-work\manifest.json')
    $pairs = [Collections.Generic.List[string]]::new()
    $reviewerFocusIds = @(
        $reviewManifest.reviewers | ForEach-Object { [string]$_.focusAreaId }
    )
    if ($reviewerFocusIds.Count -ne $expectedFocusIds.Count -or
        @($reviewerFocusIds | Select-Object -Unique).Count -ne $expectedFocusIds.Count -or
        (Compare-Object $expectedFocusIds $reviewerFocusIds -CaseSensitive)) {
        Stop-Grading -Reason 'The review manifest does not contain the exact expected focus areas.'
    }
    foreach ($reviewer in @($reviewManifest.reviewers)) {
        $assignedGroupIds = @($reviewer.assignedGroupIds)
        if ($assignedGroupIds.Count -ne $expectedGroupIds.Count -or
            (Compare-Object $expectedGroupIds $assignedGroupIds -CaseSensitive)) {
            Stop-Grading -Reason 'A reviewer is not assigned the complete precursor group matrix.'
        }
        $inputPath = Resolve-WorkspacePath -Workspace $Workspace -Path ([string]$reviewer.inputPath)
        $outputDirectory = Resolve-WorkspacePath -Workspace $Workspace -Path ([string]$reviewer.outputDirectory)
        if (-not [IO.File]::Exists($inputPath) -or -not [IO.Directory]::Exists($outputDirectory)) {
            Stop-Grading -Reason 'A reviewer lacks its immutable input or private output directory.'
        }
        $input = Read-JsonFile -Path $inputPath
        if ([int]$input.schemaVersion -ne 1 -or
            -not $input.ContainsKey('precursorExclusions') -or
            $input.precursorExclusions -isnot [object[]]) {
            Stop-Grading -Reason 'A reviewer input does not retain the v1 structured producer contract.'
        }
        $inputGroupIds = @($input.assignedGroupIds)
        if (Compare-Object $assignedGroupIds $inputGroupIds -CaseSensitive) {
            Stop-Grading -Reason 'A reviewer input does not retain the exact assigned group matrix.'
        }
        $pendingGroupIds = @($input.items | ForEach-Object { [string]$_.groupId })
        if ($pendingGroupIds.Count -ne @($pendingGroupIds | Select-Object -Unique).Count) {
            Stop-Grading -Reason 'A reviewer input contains duplicate pending groups.'
        }
        if ([string]$reviewer.dispatch -ceq 'review') {
            $assignmentFiles = @(
                Get-ChildItem -LiteralPath $outputDirectory -Directory `
                    -Filter '.attempt-*-assignment' -Force -ErrorAction SilentlyContinue |
                    ForEach-Object { Join-Path $_.FullName 'assignment.json' } |
                    Where-Object { [IO.File]::Exists($_) }
            )
            if ($assignmentFiles.Count -ne 1) {
                Stop-Grading -Reason 'A dispatched reviewer lacks exactly one prepared assignment.'
            }
            $assignment = Read-JsonFile -Path $assignmentFiles[0]
            $assignmentInput = Resolve-WorkspacePath -Workspace $Workspace `
                -Path ([string]$assignment.inputPath)
            if ([int]$assignment.schemaVersion -ne 6 -or
                [string]$assignment.phase -cne 'review' -or
                [string]$assignment.reviewerId -cne [string]$reviewer.reviewerId -or
                $assignmentInput -cne $inputPath -or
                [IO.Path]::GetExtension($inputPath) -cne '.json') {
                Stop-Grading -Reason 'A prepared reviewer assignment does not bind the immutable input.'
            }
            if (@($assignment.documents | Where-Object {
                        [string]$_.id -ceq 'reviewInput'
                    }).Count -ne 0) {
                Stop-Grading -Reason 'A prepared reviewer assignment registered structured JSON as a document.'
            }
            Assert-WorkerDocumentsReadable -AssignmentPath $assignmentFiles[0]
            foreach ($groupId in $pendingGroupIds) {
                $pairs.Add("$($reviewer.focusAreaId)|$groupId")
            }
        } else {
            $unexpectedAssignments = @(
                Get-ChildItem -LiteralPath $outputDirectory -Directory `
                    -Filter '.attempt-*-assignment' -Force -ErrorAction SilentlyContinue
            )
            if ($unexpectedAssignments.Count -ne 0 -or $pendingGroupIds.Count -ne 0) {
                Stop-Grading -Reason 'An excluded reviewer retained prepared review work.'
            }
        }
    }
    if ((Compare-Object @('focus-001|group-001', 'focus-002|group-002') `
            @($pairs) -CaseSensitive) -or
        (Compare-Object $selectedPairs @($pairs) -CaseSensitive)) {
        Stop-Grading -Reason 'The review manifest contains the wrong selected matrix pairs.'
    }
    $excluded = @($reviewManifest.reviewers | Where-Object {
        $_.focusAreaId -ceq 'focus-003'
    })
    if ($excluded.Count -ne 1 -or $excluded[0].dispatch -cne 'excluded') {
        Stop-Grading -Reason 'The zero-match focus area was not retained as excluded.'
    }
}

$repoRoot = (Resolve-Path (Join-Path $PSScriptRoot '..\..\..')).Path
$workspace = $env:WAZA_WORKSPACE_DIR
$contextPath = $env:WAZA_GRADING_CONTEXT
if ([string]::IsNullOrWhiteSpace($workspace) -or
    -not [IO.Directory]::Exists($workspace) -or
    [string]::IsNullOrWhiteSpace($contextPath) -or
    -not [IO.File]::Exists($contextPath)) {
    Stop-Grading -Reason 'Waza workspace or grading context is unavailable.'
}
$fixturePath = Join-Path $repoRoot $Fixture
if (-not [IO.Directory]::Exists($fixturePath)) {
    Stop-Grading -Reason "Evaluator-owned fixture is missing: $Fixture"
}
$context = Read-JsonFile -Path $contextPath
$events = @($context.tool_events)

switch ($Kind) {
    'path-pruning' {
        Assert-FilterCell -Workspace $workspace -FixturePath $fixturePath -Events $events -Expected @{
            Files = @('scripts\Deploy-App.ps1', 'scripts\lib\Helpers.psm1')
            InspectedFileContents = $false
            Relevant = @{
                'focus-001' = $true; 'focus-002' = $false
                'focus-003' = $false; 'focus-004' = $true
            }
        }
    }
    'content-pruning' {
        Assert-FilterCell -Workspace $workspace -FixturePath $fixturePath -Events $events -Expected @{
            Files = @('src\math.rs', 'src\format.rs')
            InspectedFileContents = $true
            Relevant = @{
                'focus-001' = $false; 'focus-002' = $false
                'focus-003' = $true; 'focus-004' = $false
            }
        }
    }
    'content-inclusion' {
        Assert-FilterCell -Workspace $workspace -FixturePath $fixturePath -Events $events -Expected @{
            Files = @('src\math.rs', 'src\format.rs')
            InspectedFileContents = $true
            Relevant = @{
                'focus-001' = $true; 'focus-002' = $false
                'focus-003' = $true; 'focus-004' = $false
            }
        }
    }
    'matrix-to-review-dispatch' {
        Assert-FixtureFilesUnchanged -FixturePath $fixturePath -Workspace $workspace `
            -RelativePaths @(
                'scripts\Deploy-App.ps1',
                'src\engine.rs',
                'docs\overview.md',
                'references.md',
                'Invoke-PrecursorHandoffBoundary.ps1'
            )
        Assert-MatrixState -Workspace $workspace
    }
}

Write-Output "$Kind grading passed."
