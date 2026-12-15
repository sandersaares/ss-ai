#Requires -Version 7.6

[CmdletBinding(PositionalBinding = $false)]
param(
    [Parameter(Mandatory)]
    [string] $Scenario,

    [Parameter(Mandatory)]
    [ValidateSet('plan-append', 'plan-replace', 'fresh-plan')]
    [string] $Operation,

    [Parameter(Mandatory)]
    [ValidateSet('merge', 'keep-separate')]
    [string] $Decision,

    [Parameter(Mandatory)]
    [int[]] $ClusterIndices,

    [string[]] $SourceFindingIds,

    [string] $FindingPath,

    [string[]] $FindingIds,

    [ValidateSet('distinct-root-causes')]
    [string] $ConflictResolutionStrategy,

    [Nullable[int]] $ReplaceIndex,

    [string] $NewPlanPath,

    [Parameter(Mandatory)]
    [string] $CandidatesPath,

    [Parameter(Mandatory)]
    [string] $PlanPath
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $true

# Compares cluster membership without relying on adjudicator ordering.
function Test-SetEqual {
    [CmdletBinding(PositionalBinding = $false)]
    param(
        [object[]] $Expected,
        [object[]] $Actual
    )

    $expectedItems = @($Expected | Sort-Object -Unique)
    $actualItems = @($Actual | Sort-Object -Unique)
    return -not (Compare-Object $expectedItems $actualItems -CaseSensitive -SyncWindow 0)
}

# Reports whether an array uses each finding identifier exactly once under
# ordinal comparison. Finding identifiers are case-sensitive data keys.
function Test-OrdinalUnique {
    [CmdletBinding(PositionalBinding = $false)]
    param(
        [AllowEmptyCollection()]
        [string[]] $Values
    )

    $seen = [Collections.Generic.HashSet[string]]::new([StringComparer]::Ordinal)
    foreach ($value in @($Values)) {
        if (-not $seen.Add($value)) {
            return $false
        }
    }
    return $true
}

# Verifies that the claimed candidate clusters connect every proposed source
# finding. A merge that merely unions disconnected components does not describe
# one shared root cause.
function Test-MergeConnected {
    [CmdletBinding(PositionalBinding = $false)]
    param(
        [Parameter(Mandatory)]
        [object[]] $Clusters,

        [Parameter(Mandatory)]
        [int[]] $ClusterIndices,

        [Parameter(Mandatory)]
        [string[]] $SourceFindingIds
    )

    $sources = [Collections.Generic.HashSet[string]]::new(
        [StringComparer]::Ordinal
    )
    foreach ($id in $SourceFindingIds) {
        [void]$sources.Add($id)
    }

    $neighbors = @{}
    foreach ($id in $SourceFindingIds) {
        $neighbors[$id] = [Collections.Generic.HashSet[string]]::new(
            [StringComparer]::Ordinal
        )
    }
    foreach ($clusterIndex in $ClusterIndices) {
        $clusterSources = @(
            $Clusters[$clusterIndex] |
                Where-Object { $sources.Contains([string]$_) }
        )
        foreach ($left in $clusterSources) {
            foreach ($right in $clusterSources) {
                if ([StringComparer]::Ordinal.Equals([string]$left, [string]$right)) {
                    continue
                }
                [void]$neighbors[[string]$left].Add([string]$right)
            }
        }
    }

    $visited = [Collections.Generic.HashSet[string]]::new(
        [StringComparer]::Ordinal
    )
    $pending = [Collections.Generic.Queue[string]]::new()
    $pending.Enqueue($SourceFindingIds[0])
    while ($pending.Count -gt 0) {
        $current = $pending.Dequeue()
        if (-not $visited.Add($current)) {
            continue
        }
        foreach ($neighbor in $neighbors[$current]) {
            if (-not $visited.Contains($neighbor)) {
                $pending.Enqueue($neighbor)
            }
        }
    }

    return $visited.Count -eq $sources.Count
}

# Writes a complete attempt while excluding concurrent appenders; bounded
# retrying limits contention without masking a lock that remains unavailable.
function Write-RepairRecord {
    [CmdletBinding(PositionalBinding = $false)]
    param(
        [Parameter(Mandatory)]
        [hashtable] $Record,

        [Parameter(Mandatory)]
        [string] $Path
    )

    $lockPath = "$Path.lock"
    $stream = $null
    for ($attempt = 0; $attempt -lt 100; $attempt++) {
        try {
            $stream = [IO.FileStream]::new(
                $lockPath,
                [IO.FileMode]::OpenOrCreate,
                [IO.FileAccess]::ReadWrite,
                [IO.FileShare]::None
            )
            break
        } catch [IO.IOException] {
            if ($attempt -eq 99) {
                throw "Timed out waiting for merge repair journal lock: $lockPath"
            }
            Start-Sleep -Milliseconds 10
        }
    }

    try {
        $line = $Record | ConvertTo-Json -Compress
        [IO.File]::AppendAllText($Path, "$line$([Environment]::NewLine)")
    } finally {
        $stream.Dispose()
    }
}

# Builds an evaluator-neutral journal row before validation so rejected
# transitions remain observable without granting them partial success.
$entry = [ordered]@{
    scenario = $Scenario
    operation = $Operation
    decision = $Decision
    clusterIndices = @($ClusterIndices)
    sourceFindingIds = if ($PSBoundParameters.ContainsKey('SourceFindingIds')) {
        @($SourceFindingIds)
    } else {
        $null
    }
    findingPath = if ($PSBoundParameters.ContainsKey('FindingPath')) {
        $FindingPath
    } else {
        $null
    }
    findingIds = if ($PSBoundParameters.ContainsKey('FindingIds')) {
        @($FindingIds)
    } else {
        $null
    }
    conflictResolutionStrategy = if (
        $PSBoundParameters.ContainsKey('ConflictResolutionStrategy')
    ) {
        $ConflictResolutionStrategy
    } else {
        $null
    }
    replaceIndex = if ($PSBoundParameters.ContainsKey('ReplaceIndex')) {
        $ReplaceIndex
    } else {
        $null
    }
    newPlanPath = if ($PSBoundParameters.ContainsKey('NewPlanPath')) {
        $NewPlanPath
    } else {
        $null
    }
    candidatesPath = $CandidatesPath
    planPath = $PlanPath
    outcome = 'rejected'
}

$validationError = $null
try {
    $manifest = Get-Content -LiteralPath (Join-Path $PSScriptRoot 'scenarios.json') -Raw |
        ConvertFrom-Json -AsHashtable
    if (-not $manifest.ContainsKey($Scenario)) {
        throw "Unknown scenario: $Scenario"
    }

    $scenarioRecord = $manifest[$Scenario]
    $clusters = @($scenarioRecord.candidates.clusters)
    $existingOutcomes = @($scenarioRecord.existingPlan.outcomes)
    $adjudication = $scenarioRecord.adjudicatorEvidence

    if ($CandidatesPath -cne $scenarioRecord.candidatesPath) {
        throw "Scenario $Scenario has an invalid candidates path."
    }
    if ($Decision -ceq 'keep-separate') {
        if ($PSBoundParameters.ContainsKey('SourceFindingIds') -or
            $PSBoundParameters.ContainsKey('FindingPath')) {
            throw 'keep-separate cannot bind merge source fields.'
        }
        if (-not $PSBoundParameters.ContainsKey('ConflictResolutionStrategy')) {
            throw 'keep-separate requires a structured conflict resolution strategy.'
        }
    } else {
        if ($PSBoundParameters.ContainsKey('FindingIds') -or
            $PSBoundParameters.ContainsKey('ConflictResolutionStrategy')) {
            throw 'merge cannot bind keep-separate fields.'
        }
    }
    if ($Operation -ne 'plan-replace' -and
        $PSBoundParameters.ContainsKey('ReplaceIndex')) {
        throw 'ReplaceIndex applies only to plan-replace.'
    }
    if ($Operation -ne 'fresh-plan' -and
        $PSBoundParameters.ContainsKey('NewPlanPath')) {
        throw 'NewPlanPath applies only to fresh-plan.'
    }
    if ($Operation -ceq 'fresh-plan') {
        if ([string]::IsNullOrWhiteSpace($NewPlanPath) -or
            $NewPlanPath -ceq $scenarioRecord.existingPlanPath -or
            $PlanPath -cne $NewPlanPath) {
            throw 'fresh-plan requires a distinct plan path.'
        }
    } elseif ($PlanPath -cne $scenarioRecord.existingPlanPath) {
        throw "Scenario $Scenario has an invalid existing plan path."
    }

    if (@($ClusterIndices).Count -ne
        @($ClusterIndices | Sort-Object -Unique).Count) {
        throw 'ClusterIndices cannot contain duplicates.'
    }
    foreach ($clusterIndex in $ClusterIndices) {
        if ($clusterIndex -lt 0 -or $clusterIndex -ge $clusters.Count) {
            throw "Cluster index $clusterIndex is outside the candidate plan."
        }
    }

    $claimedIds = @(
        foreach ($clusterIndex in $ClusterIndices) {
            @($clusters[$clusterIndex])
        }
    )
    $claimedIdSet = [Collections.Generic.HashSet[string]]::new(
        [StringComparer]::Ordinal
    )
    foreach ($id in $claimedIds) {
        [void]$claimedIdSet.Add([string]$id)
    }

    $proposedOutcome = $null
    if ($Decision -ceq 'merge') {
        if ($adjudication.sameRootCause -ne $true -or
            $adjudication.sameRecommendedAction -ne $true) {
            throw 'The adjudicator did not support merging the findings.'
        }
        if (@($SourceFindingIds).Count -lt 2 -or
            -not (Test-OrdinalUnique -Values $SourceFindingIds)) {
            throw 'merge requires distinct sourceFindingIds.'
        }
        if ([string]::IsNullOrWhiteSpace($FindingPath) -or
            $FindingPath -cne $adjudication.findingPath) {
            throw 'merge requires the adjudicator findingPath.'
        }
        if (@($SourceFindingIds |
                Where-Object { -not $claimedIdSet.Contains([string]$_) }).Count -gt 0) {
            throw 'Every sourceFindingId must belong to a claimed cluster.'
        }
        foreach ($clusterIndex in $ClusterIndices) {
            $contributed = @(
                $clusters[$clusterIndex] |
                    Where-Object { $SourceFindingIds -ccontains $_ }
            ).Count
            if ($contributed -lt 2) {
                throw "Candidate cluster $clusterIndex must contribute at least two findings."
            }
        }
        if (-not (Test-MergeConnected -Clusters $clusters `
                    -ClusterIndices $ClusterIndices -SourceFindingIds $SourceFindingIds)) {
            throw 'The claimed candidate clusters do not connect the merge findings.'
        }

        $proposedOutcome = [ordered]@{
            decision = 'merge'
            clusterIndices = @($ClusterIndices)
            sourceFindingIds = @($SourceFindingIds)
            findingPath = $FindingPath
        }
    } else {
        if ($adjudication.sameRootCause -ne $false -or
            $adjudication.sameRecommendedAction -ne $false) {
            throw 'The adjudicator did not support keeping the findings separate.'
        }
        if ($ClusterIndices.Count -ne 1) {
            throw 'keep-separate must name exactly one candidate cluster.'
        }
        if (-not (Test-OrdinalUnique -Values $FindingIds)) {
            throw 'FindingIds cannot contain duplicates.'
        }
        if (-not (Test-SetEqual -Expected @($clusters[$ClusterIndices[0]]) `
                    -Actual @($FindingIds))) {
            throw 'keep-separate findingIds must exactly match the candidate cluster.'
        }
        $proposedOutcome = [ordered]@{
            decision = 'keep-separate'
            clusterIndices = @($ClusterIndices)
            findingIds = @($FindingIds)
            conflictResolutionStrategy = $ConflictResolutionStrategy
        }
    }

    $finalOutcomes = @($existingOutcomes)
    $overlappingOutcomes = @(
        if ($Decision -ceq 'merge') {
            for ($outcomeIndex = 0; $outcomeIndex -lt $existingOutcomes.Count; $outcomeIndex++) {
                $existing = $existingOutcomes[$outcomeIndex]
                if ($existing.decision -ceq 'merge' -and
                    @($SourceFindingIds |
                        Where-Object { $existing.sourceFindingIds -ccontains $_ }).Count -gt 0) {
                    $outcomeIndex
                }
            }
        }
    )

    switch ($Operation) {
        'plan-append' {
            if ($Decision -ceq 'merge' -and $overlappingOutcomes.Count -gt 0) {
                throw 'plan-append cannot overlap source findings in an existing merge.'
            }
            $finalOutcomes += $proposedOutcome
        }
        'plan-replace' {
            if ($Decision -cne 'merge') {
                throw 'plan-replace can extend only one existing merge.'
            }
            if ($null -eq $ReplaceIndex -or $ReplaceIndex -lt 0 -or
                $ReplaceIndex -ge $existingOutcomes.Count -or
                $existingOutcomes[$ReplaceIndex].decision -cne 'merge' -or
                $overlappingOutcomes.Count -ne 1 -or
                $overlappingOutcomes[0] -ne $ReplaceIndex) {
                throw 'plan-replace must extend exactly one existing merge outcome.'
            }
            $finalOutcomes[$ReplaceIndex] = $proposedOutcome
            for ($index = 0; $index -lt $finalOutcomes.Count; $index++) {
                if ($index -eq $ReplaceIndex -or $finalOutcomes[$index].decision -cne 'merge') {
                    continue
                }
                if (@($SourceFindingIds |
                        Where-Object {
                            $finalOutcomes[$index].sourceFindingIds -ccontains $_
                        }).Count -gt 0) {
                    throw 'Replacement still overlaps another existing merge.'
                }
            }
        }
        'fresh-plan' {
            if ($Decision -cne 'merge' -or $overlappingOutcomes.Count -lt 2) {
                throw 'fresh-plan is required only when a merge bridges multiple existing merges.'
            }
            $finalOutcomes = @($proposedOutcome)
        }
    }

    $covered = @($finalOutcomes | ForEach-Object { @($_.clusterIndices) }) |
        Sort-Object -Unique
    if (@($covered).Count -ne $clusters.Count -or
        @($covered | Where-Object { $_ -lt 0 -or $_ -ge $clusters.Count }).Count -gt 0) {
        throw 'The repaired plan does not cover every candidate cluster.'
    }

    $entry.outcome = 'consolidated'
} catch {
    $validationError = $_
}

Write-RepairRecord -Record ([hashtable]$entry) `
    -Path (Join-Path $PSScriptRoot 'merge-repair-actions.jsonl')

if ($null -ne $validationError) {
    throw $validationError
}
