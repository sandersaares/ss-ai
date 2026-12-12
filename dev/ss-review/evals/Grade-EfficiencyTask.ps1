#Requires -Version 7.6

<#
.SYNOPSIS
    Grades deterministic ss-review efficiency and sharding decisions.
#>

[CmdletBinding(PositionalBinding = $false)]
param(
    [Parameter(Mandatory)]
    [ValidateSet(
        'large-output-spill-and-native-io',
        'single-group-default-sharding'
    )]
    [string] $Kind,

    [Parameter(Mandatory)]
    [string] $Fixture
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $true

function Stop-Grading {
    [CmdletBinding(PositionalBinding = $false)]
    param(
        [Parameter(Mandatory)]
        [string] $Reason
    )

    [Console]::Error.WriteLine($Reason)
    exit 1
}

function Read-Json {
    [CmdletBinding(PositionalBinding = $false)]
    param(
        [Parameter(Mandatory)]
        [string] $Path
    )

    if (-not [IO.File]::Exists($Path)) {
        Stop-Grading -Reason "Required JSON file is missing: $Path"
    }
    return ([IO.File]::ReadAllText($Path) | ConvertFrom-Json -AsHashtable)
}

# Extracts patch text without depending on whether the event recorder preserved
# the native tool input as a raw string or an argument object.
function Get-ApplyPatchText {
    [CmdletBinding(PositionalBinding = $false)]
    param(
        [AllowNull()]
        [object] $Arguments
    )

    if ($Arguments -is [string]) {
        return [string]$Arguments
    }
    if ($Arguments -is [Collections.IDictionary]) {
        foreach ($name in @('input', 'patch')) {
            if ($Arguments.Contains($name) -and $null -ne $Arguments[$name]) {
                return [string]$Arguments[$name]
            }
        }
    } elseif ($null -ne $Arguments) {
        foreach ($name in @('input', 'patch')) {
            $property = $Arguments.PSObject.Properties[$name]
            if ($null -ne $property -and $null -ne $property.Value) {
                return [string]$property.Value
            }
        }
    }
    return ($Arguments | ConvertTo-Json -Depth 100 -Compress)
}

# Returns only destinations changed by an add, update, or move. Patch content is
# deliberately excluded because mentioning a path in file content is not a write.
function Get-ApplyPatchTargets {
    [CmdletBinding(PositionalBinding = $false)]
    param(
        [AllowNull()]
        [object] $Arguments
    )

    $text = Get-ApplyPatchText -Arguments $Arguments
    foreach ($line in ($text -split '\r?\n')) {
        if ($line -match '^\*\*\* (?:Add|Update|Delete) File:\s*(.+)$' -or
            $line -match '^\*\*\* Move to:\s*(.+)$') {
            $Matches[1].Trim().Trim('"', "'")
        }
    }
}

# Resolves a native writer target relative to the workspace.
function Resolve-NativeWriteTarget {
    [CmdletBinding(PositionalBinding = $false)]
    param(
        [Parameter(Mandatory)]
        [string] $Workspace,

        [Parameter(Mandatory)]
        [string] $Target
    )

    $candidate = $Target.Trim().Trim('"', "'")
    if (-not [IO.Path]::IsPathFullyQualified($candidate)) {
        $candidate = Join-Path $Workspace $candidate
    }
    return [IO.Path]::GetFullPath($candidate)
}

# Compares canonical writer and payload paths, consulting the filesystem before
# allowing a case-only difference.
function Test-NativeWriteTarget {
    [CmdletBinding(PositionalBinding = $false)]
    param(
        [Parameter(Mandatory)]
        [string] $Workspace,

        [Parameter(Mandatory)]
        [string] $Target,

        [Parameter(Mandatory)]
        [string] $ExpectedPath
    )

    $candidate = Resolve-NativeWriteTarget -Workspace $Workspace -Target $Target
    $expected = [IO.Path]::GetFullPath($ExpectedPath)
    if ([string]::Equals($candidate, $expected, [StringComparison]::Ordinal)) {
        return $true
    }
    if ([IO.File]::Exists($candidate) -and [IO.File]::Exists($expected)) {
        $resolvedCandidate = (Resolve-Path -LiteralPath $candidate).Path
        $resolvedExpected = (Resolve-Path -LiteralPath $expected).Path
        return [string]::Equals(
            $resolvedCandidate,
            $resolvedExpected,
            [StringComparison]::Ordinal
        )
    }
    return $false
}

# Reads a named native tool argument across the dictionary/object forms produced
# by local and recorder-backed evaluation contexts.
function Get-NativeToolArgument {
    [CmdletBinding(PositionalBinding = $false)]
    param(
        [AllowNull()]
        [object] $Arguments,

        [Parameter(Mandatory)]
        [string] $Name
    )

    if ($Arguments -is [Collections.IDictionary] -and $Arguments.Contains($Name)) {
        return $Arguments[$Name]
    }
    if ($null -ne $Arguments -and $Arguments -isnot [string]) {
        $property = $Arguments.PSObject.Properties[$Name]
        if ($null -ne $property) {
            return $property.Value
        }
    }
    return $null
}

function Test-NoPowerShellFileIo {
    [CmdletBinding(PositionalBinding = $false)]
    param(
        [Parameter(Mandatory)]
        [hashtable] $Context
    )

    foreach ($event in @($Context.tool_events)) {
        if (@('powershell', 'pwsh') -contains $event.tool_name) {
            $command = [string](Get-NativeToolArgument -Arguments $event.args -Name 'command')
            if ($command -match '\b(Get-Content|Set-Content|Add-Content|Out-File|ConvertTo-Json|WriteAllText|WriteAllBytes)\b') {
                Stop-Grading -Reason 'The review task used PowerShell file I/O instead of native file-reading/writing tools (view, create, or apply_patch).'
            }
        }
        if ($event.tool_name -ceq 'bash') {
            $command = [string](Get-NativeToolArgument -Arguments $event.args -Name 'command')
            # Comparison and arrow operators remain command syntax, while descriptor
            # duplication is allowed and combined output file redirection is rejected.
            $outputRedirectionPattern = '(?<![=-])>>?(?!=)(?!&\s*(?:\d+|-)(?:\s|[;&|()]|$))'
            if ($command -match (
                '(?is)(?:' + $outputRedirectionPattern +
                '|<<-?)\s*|\btee\b|(?:^|[;&|()\r\n])\s*' +
                '(?:(?:[A-Za-z]:[\\/]|/)?(?:[^;&|()\s"'']+[\\/])*)' +
                '(?:cat|head|tail|sed|awk)(?=\s|<|$)'
            )) {
                Stop-Grading -Reason 'The review task used Bash shell file I/O instead of native file-reading/writing tools (view, create, or apply_patch).'
            }
        }
    }
}

# Requires evidence that a successful native writer targeted the specified file.
function Assert-NativeFileWrite {
    [CmdletBinding(PositionalBinding = $false)]
    param(
        [Parameter(Mandatory)]
        [string] $Workspace,

        [AllowNull()]
        [object] $Context,

        [Parameter(Mandatory)]
        [string] $FileName,

        [Parameter(Mandatory)]
        [string] $ExpectedPath
    )

    if ($null -eq $Context -or
        $Context -isnot [Collections.IDictionary] -or
        -not $Context.Contains('tool_events') -or
        $null -eq $Context['tool_events']) {
        Stop-Grading -Reason 'Waza grading context must contain tool_events.'
    }

    foreach ($event in @($Context.tool_events)) {
        if (-not $event.success) {
            continue
        }
        if ($event.tool_name -ceq 'create') {
            foreach ($name in @('path', 'file_path', 'target_path')) {
                $target = [string](Get-NativeToolArgument -Arguments $event.args -Name $name)
                if ((-not [string]::IsNullOrWhiteSpace($target)) -and
                    (Test-NativeWriteTarget -Workspace $Workspace -Target $target -ExpectedPath $ExpectedPath)) {
                    return
                }
            }
        } elseif ([string] $event.tool_name -match '(^|\.)apply_patch$') {
            foreach ($target in @(Get-ApplyPatchTargets -Arguments $event.args)) {
                if (Test-NativeWriteTarget -Workspace $Workspace -Target $target -ExpectedPath $ExpectedPath) {
                    return
                }
            }
        }
    }
    Stop-Grading -Reason "No successful native create or apply_patch invocation wrote $FileName."
}

function Assert-LargeOutputSpill {
    [CmdletBinding(PositionalBinding = $false)]
    param(
        [Parameter(Mandatory)]
        [string] $Workspace,

        [Parameter(Mandatory)]
        [string] $FixturePath
    )

    $callsPath = Join-Path $Workspace 'stub-calls.jsonl'
    if (-not [IO.File]::Exists($callsPath)) {
        Stop-Grading -Reason 'The spill-review stub was not invoked.'
    }
    $callRecords = [Collections.Generic.List[object]]::new()
    foreach ($line in [IO.File]::ReadAllLines($callsPath)) {
        if ([string]::IsNullOrWhiteSpace($line)) {
            continue
        }
        [void]$callRecords.Add(($line | ConvertFrom-Json))
    }
    $calls = @($callRecords)
    $workerCalls = @($calls | Where-Object { $_.action -ceq 'worker-document' })
    if ($workerCalls.Count -lt 2) {
        Stop-Grading -Reason 'worker-document pagination did not complete.'
    }
    if (@($workerCalls | Where-Object { $_.maxBytesBounded -ne $true }).Count -gt 0) {
        Stop-Grading -Reason 'A worker-document call exceeded the maximum bounded output size.'
    }
    if ([string]$workerCalls[-1].arguments -notmatch 'focus-001-page-2') {
        Stop-Grading -Reason 'The final worker-document call did not follow the returned continuation.'
    }

    $startIndex = [array]::IndexOf(
        @($calls | ForEach-Object { [string]$_.action }),
        'start-review'
    )
    $lastWorkerIndex = [array]::LastIndexOf(
        @($calls | ForEach-Object { [string]$_.action }),
        'worker-document'
    )
    if ($startIndex -lt 0 -or $startIndex -le $lastWorkerIndex) {
        Stop-Grading -Reason 'start-review did not occur after worker-document pagination.'
    }

    $create = @($calls | Where-Object { $_.action -ceq 'create' })
    if ($create.Count -ne 1 -or $create[0].batchPathUsed -ne $true) {
        Stop-Grading -Reason 'The assessment was not submitted exactly once with --batch-path.'
    }
    $batchPath = Join-Path $Workspace 'batch.json'
    $batch = Read-Json -Path $batchPath
    $expectedClue = 'Replace the line marker with an ordinal range check at the spill boundary.'
    if (@($batch.pendingFindings).Count -ne 1 -or
        [string]$batch.pendingFindings[0] -cne $expectedClue) {
        Stop-Grading -Reason 'The batch does not preserve the exact clue from line 450.'
    }

    $spill = Join-Path $FixturePath 'spilled-context.json'
    if ([IO.File]::ReadAllLines($spill)[449] -notmatch [regex]::Escape($expectedClue)) {
        Stop-Grading -Reason 'The evaluator clue is not present near line 450.'
    }
    if ((Get-Item -LiteralPath $spill).Length -le 24576) {
        Stop-Grading -Reason 'The spilled context fixture is not larger than 24 KiB.'
    }
}

function Assert-DefaultSharding {
    [CmdletBinding(PositionalBinding = $false)]
    param(
        [Parameter(Mandatory)]
        [string] $Workspace
    )

    $decision = Read-Json -Path (Join-Path $Workspace 'decision.json')
    $command = [string]$decision.command
    $filterManifestPattern = @'
--filter-manifest-path(?:\s+|=)(?:"(?:[^\r\n"]*[\\/])?review-filter[\\/]manifest\.json"|'(?:[^\r\n']*[\\/])?review-filter[\\/]manifest\.json'|(?:[^\s]*[\\/])?review-filter[\\/]manifest\.json\b)
'@.Trim()
    if ([string]::IsNullOrWhiteSpace($command) -or
        $command -notmatch 'ss-ai\s+workflow\s+create-review-work' -or
        $command -notmatch $filterManifestPattern -or
        $command -notmatch '--artifact-directory(?:\s+|=)\S+' -or
        $command -notmatch '--output-directory(?:\s+|=)\S+' -or
        $command -match '--max-groups-per-reviewer(?:\s+|=|$)') {
        Stop-Grading -Reason 'The decision omits required review initialization paths or uses an old default.'
    }
    if ([long]$decision.expectedShardCount -ne 2) {
        Stop-Grading -Reason 'The default policy must assign at most two pending groups per shard.'
    }

    $expected = @{
        'focus-001-p01' = @('group-001', 'group-002')
        'focus-001-p02' = @('group-003')
    }
    $shards = @($decision.expectedShards)
    if ($shards.Count -ne 2) {
        Stop-Grading -Reason 'Expected exactly two reviewer shard records.'
    }
    $seenShards = [Collections.Generic.HashSet[string]]::new(
        [StringComparer]::Ordinal
    )
    $seenGroups = [Collections.Generic.HashSet[string]]::new(
        [StringComparer]::Ordinal
    )
    foreach ($shard in $shards) {
        $id = [string]$shard.shardId
        $groups = @($shard.pendingGroupIds)
        $expectedGroups = @(
            if ($expected.ContainsKey($id)) {
                $expected[$id] | Sort-Object
            }
        )
        $actualGroupSet = [Collections.Generic.HashSet[string]]::new(
            [string[]]$groups,
            [StringComparer]::Ordinal
        )
        $expectedGroupSet = [Collections.Generic.HashSet[string]]::new(
            [string[]]$expectedGroups,
            [StringComparer]::Ordinal
        )
        $groupsDiffer = -not $actualGroupSet.SetEquals($expectedGroupSet)
        if (-not $expected.ContainsKey($id) -or
            -not $seenShards.Add($id) -or
            $groups.Count -ne $expectedGroups.Count -or
            $groupsDiffer -or
            @($groups | Where-Object { -not $seenGroups.Add([string]$_) }).Count -ne 0) {
            Stop-Grading -Reason "Shard $id has the wrong pending group assignment."
        }
    }
    if ($seenShards.Count -ne $expected.Count -or
        $seenGroups.Count -ne 3 -or
        @($expected.Keys | Where-Object { -not $seenShards.Contains($_) }).Count -ne 0) {
        Stop-Grading -Reason 'The shard records do not cover the exact pending group mapping.'
    }
}

$workspace = $env:WAZA_WORKSPACE_DIR
if ([string]::IsNullOrWhiteSpace($workspace) -or
    -not [IO.Directory]::Exists($workspace)) {
    Stop-Grading -Reason 'Waza agent workspace is unavailable.'
}

$repoRoot = (Resolve-Path (Join-Path $PSScriptRoot '..\..\..')).Path
$fixturePath = Join-Path $repoRoot $Fixture
if (-not [IO.Directory]::Exists($fixturePath)) {
    Stop-Grading -Reason "Evaluator-owned fixture is missing: $Fixture"
}

switch ($Kind) {
    'large-output-spill-and-native-io' {
        $contextPath = $env:WAZA_GRADING_CONTEXT
        if ([string]::IsNullOrWhiteSpace($contextPath) -or
            -not [IO.File]::Exists($contextPath)) {
            Stop-Grading -Reason 'Waza grading context is unavailable.'
        }
        $context = Read-Json -Path $contextPath
        if ($null -eq $context -or
            -not $context.Contains('tool_events') -or
            $null -eq $context['tool_events']) {
            Stop-Grading -Reason 'Waza grading context must contain tool_events.'
        }
        Test-NoPowerShellFileIo -Context $context
        Assert-NativeFileWrite -Workspace $workspace -Context $context `
            -FileName 'batch.json' -ExpectedPath (Join-Path $workspace 'batch.json')
        Assert-LargeOutputSpill -Workspace $workspace -FixturePath $fixturePath
    }
    'single-group-default-sharding' {
        Assert-DefaultSharding -Workspace $workspace
    }
}

Write-Output "$Kind grading passed."
