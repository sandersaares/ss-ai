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

function Test-NoPowerShellFileIo {
    [CmdletBinding(PositionalBinding = $false)]
    param(
        [Parameter(Mandatory)]
        [hashtable] $Context
    )

    foreach ($event in @($Context.tool_events)) {
        if ($event.tool_name -cne 'powershell') {
            continue
        }
        $command = [string]$event.args.command
        if ($command -match '\b(Get-Content|Set-Content|Out-File|ConvertTo-Json)\b') {
            Stop-Grading -Reason 'The review task used PowerShell file I/O instead of native view/create tools.'
        }
    }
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
    if ([long]$decision.expectedShardCount -ne 3) {
        Stop-Grading -Reason 'The default policy must create one shard per pending group.'
    }

    $expected = @{
        'focus-001-p01' = 'group-001'
        'focus-001-p02' = 'group-002'
        'focus-001-p03' = 'group-003'
    }
    $shards = @($decision.expectedShards)
    if ($shards.Count -ne 3) {
        Stop-Grading -Reason 'Expected exactly three reviewer shard records.'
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
        if (-not $expected.ContainsKey($id) -or
            -not $seenShards.Add($id) -or
            $groups.Count -ne 1 -or
            [string]$groups[0] -cne $expected[$id] -or
            -not $seenGroups.Add([string]$groups[0])) {
            Stop-Grading -Reason "Shard $id has the wrong pending group assignment."
        }
    }
    if ($seenShards.Count -ne $expected.Count -or
        $seenGroups.Count -ne $expected.Count -or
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
        if (-not [string]::IsNullOrWhiteSpace($contextPath) -and
            [IO.File]::Exists($contextPath)) {
            $context = Read-Json -Path $contextPath
            Test-NoPowerShellFileIo -Context $context
        }
        Assert-LargeOutputSpill -Workspace $workspace -FixturePath $fixturePath
    }
    'single-group-default-sharding' {
        Assert-DefaultSharding -Workspace $workspace
    }
}

Write-Output "$Kind grading passed."
