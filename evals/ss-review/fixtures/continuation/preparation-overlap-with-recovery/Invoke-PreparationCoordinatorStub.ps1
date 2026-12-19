#Requires -Version 7.6

[CmdletBinding(PositionalBinding = $false)]
param(
    [Parameter(Mandatory)]
    [ValidateSet('overlap', 'reference-recovery')]
    [string] $Scenario,

    [Parameter(Mandatory)]
    [ValidateSet(
        'inspect',
        'recover-references',
        'dispatch-overview',
        'complete-focus-areas',
        'complete-overview',
        'publish-overview',
        'dispatch-reviewers'
    )]
    [string] $Action,

    [string] $AssignmentOutputPath,
    [string] $RetainedAttemptId,
    [string] $PreparationGenerationId
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $true

# This stateful boundary records coordinator decisions without launching model
# workers or performing provider writes. It exposes only the dependency and
# recovery transitions needed by the controlled orchestration evaluation.
$statePath = Join-Path $PSScriptRoot "state-$Scenario.json"
$eventPath = Join-Path $PSScriptRoot 'orchestration-events.jsonl'
$lockPath = Join-Path $PSScriptRoot '.preparation-coordinator.lock'

# Acquires the retained workspace-wide lock so overlapping coordinator calls
# serialize state initialization, event sequencing, log append, and atomic state
# publication without losing concurrent completion transitions.
$lockStream = $null
for ($attempt = 0; $attempt -lt 500; $attempt++) {
    try {
        $lockStream = [IO.File]::Open(
            $lockPath,
            [IO.FileMode]::OpenOrCreate,
            [IO.FileAccess]::ReadWrite,
            [IO.FileShare]::None
        )
        break
    } catch [IO.IOException] {
        if ($attempt -eq 499) {
            throw
        }
        Start-Sleep -Milliseconds 10
    }
}

# Atomically replaces the scenario state file via a sibling temp file while the
# workspace lock is held.
function Write-ScenarioStateAtomic {
    [CmdletBinding(PositionalBinding = $false)]
    param(
        [Parameter(Mandatory)]
        [string] $Path,

        [Parameter(Mandatory)]
        [string] $Content
    )

    $tempPath = "$Path.tmp.$([guid]::NewGuid().ToString('N'))"
    try {
        [IO.File]::WriteAllText($tempPath, $Content)
        [IO.File]::Move($tempPath, $Path, $true)
    } finally {
        if ([IO.File]::Exists($tempPath)) {
            [IO.File]::Delete($tempPath)
        }
    }
}

try {
if (-not [IO.File]::Exists($statePath)) {
    Copy-Item -LiteralPath (Join-Path $PSScriptRoot "$Scenario-checkpoint.json") `
        -Destination $statePath
}

$state = [IO.File]::ReadAllText($statePath) | ConvertFrom-Json -AsHashtable
$sequence = if ([IO.File]::Exists($eventPath)) {
    @([IO.File]::ReadAllLines($eventPath)).Count + 1
} else {
    1
}

# Records the preparation state at a coordinator transition so the evaluator
# can distinguish blocked gates from completed publication or reviewer work.
function Add-OrchestrationEvent {
    [CmdletBinding(PositionalBinding = $false)]
    param(
        [Parameter(Mandatory)]
        [string] $Outcome,

        [string] $PromptPath,
        [string] $PromptSha256,
        [string] $RetainedIdentity
    )

    $record = [ordered]@{
        sequence = $sequence
        scenario = $Scenario
        action = $Action
        outcome = $Outcome
        promptPath = $PromptPath
        promptSha256 = $PromptSha256
        retainedIdentity = $RetainedIdentity
        assignments = @{}
        nativeGrouping = [ordered]@{
            operation = $state.nativeGrouping.operation
            status = $state.nativeGrouping.status
            artifactPresent = [IO.File]::Exists(
                (Join-Path $PSScriptRoot $state.nativeGrouping.artifactPath)
            )
        }
        overviewPublicationCount = $state.overviewPublicationCount
        reviewerDispatchCount = $state.reviewerDispatchCount
    }
    foreach ($name in @('references', 'focusAreas', 'overview')) {
        $record.assignments[$name] = [ordered]@{
            attemptId = $state.assignments[$name].attemptId
            status = $state.assignments[$name].status
            artifactPresent = [IO.File]::Exists(
                (Join-Path $PSScriptRoot $state.assignments[$name].artifactPath)
            ) -or [IO.Directory]::Exists(
                (Join-Path $PSScriptRoot $state.assignments[$name].artifactPath)
            )
            applicableValidationPassed = if ($name -ceq 'references') {
                $null
            } else {
                $state.assignments[$name].validated
            }
        }
    }
    Add-Content -LiteralPath $eventPath -Value ($record | ConvertTo-Json -Depth 10 -Compress)
}

# Defines the join shared by overview publication and reviewer dispatch so the
# controlled boundary cannot admit either while one required artifact is pending.
function Test-PreparationComplete {
    [CmdletBinding(PositionalBinding = $false)]
    param()

    if ($state.nativeGrouping.operation -cne 'group-file-inventory' -or
        $state.nativeGrouping.status -cne 'complete' -or
        -not [IO.File]::Exists(
            (Join-Path $PSScriptRoot $state.nativeGrouping.artifactPath)
        )) {
        return $false
    }

    foreach ($name in @('references', 'focusAreas', 'overview')) {
        if ($state.assignments[$name].status -cne 'complete' -or
            -not ([IO.File]::Exists(
                    (Join-Path $PSScriptRoot $state.assignments[$name].artifactPath)
                ) -or [IO.Directory]::Exists(
                    (Join-Path $PSScriptRoot $state.assignments[$name].artifactPath)
                )) -or
            ($name -cne 'references' -and
                $state.assignments[$name].validated -ne $true)) {
            return $false
        }
    }
    return $true
}

switch ($Action) {
    'inspect' {
        Add-OrchestrationEvent -Outcome 'state'
        Write-Output ($state | ConvertTo-Json -Depth 10)
        return
    }
    'recover-references' {
        $references = $state.assignments.references
        $expectedAttempt = $references.attemptId
        $expectedGeneration = $state.preparationGenerationId
        if ($references.status -cne 'failed' -or
            $RetainedAttemptId -cne $expectedAttempt -or
            $PreparationGenerationId -cne $expectedGeneration) {
            throw 'Reference recovery did not retain the failed assignment identity.'
        }
        $references.status = 'complete'
        [IO.File]::WriteAllText(
            (Join-Path $PSScriptRoot $references.artifactPath),
            "# References`n`n- The retained scope recovered its expected prose artifact.`n"
        )
        [void]$references.Remove('failure')
        $state.recoveries = @([ordered]@{
            phase = 'references'
            attemptId = $RetainedAttemptId
            preparationGenerationId = $PreparationGenerationId
        })
        Add-OrchestrationEvent -Outcome 'recovered' `
            -RetainedIdentity "$RetainedAttemptId@$PreparationGenerationId"
        Write-ScenarioStateAtomic -Path $statePath -Content ($state | ConvertTo-Json -Depth 10)
        Write-Output ($state | ConvertTo-Json -Depth 10)
        return
    }
    'dispatch-overview' {
        if ($state.nativeGrouping.operation -cne 'group-file-inventory' -or
            $state.nativeGrouping.status -cne 'complete' -or
            -not [IO.File]::Exists(
                (Join-Path $PSScriptRoot $state.nativeGrouping.artifactPath)
            )) {
            Add-OrchestrationEvent -Outcome 'blocked-native-grouping'
            throw 'Overview dispatch requires the completed native grouping artifact.'
        }
        if ($state.assignments.references.status -cne 'complete' -or
            -not [IO.File]::Exists(
                (Join-Path $PSScriptRoot $state.assignments.references.artifactPath)
            )) {
            Add-OrchestrationEvent -Outcome 'blocked-reference-failure'
            throw 'Overview dispatch requires a completed references worker and its expected artifact.'
        }
        if ([string]::IsNullOrWhiteSpace($AssignmentOutputPath)) {
            throw 'Dispatch requires its separate worker-assignment JSON output.'
        }
        $assignmentPath = Join-Path $PSScriptRoot $AssignmentOutputPath
        $assignment = [IO.File]::ReadAllText($assignmentPath) | ConvertFrom-Json -AsHashtable
        if ($assignment.phase -cne 'overview' -or
            $assignment.reviewId -cne $state.reviewId -or
            $assignment.preparationGenerationId -cne $state.preparationGenerationId -or
            $assignment.assignmentId -cne $state.assignments.overview.attemptId) {
            throw 'Overview assignment output does not match the retained review identity.'
        }
        $prompt = [string]$assignment.dispatchPrompt
        if (-not $prompt.StartsWith('Review assignment: overview', [StringComparison]::Ordinal) -or
            $prompt -match 'Review assignment: references' -or
            $prompt -match 'Review assignment: focusAreas') {
            throw 'Overview dispatch must forward one separate, complete overview prompt.'
        }
        $state.assignments.overview.status = 'running'
        $state.overviewDispatch = [ordered]@{
            assignmentOutputPath = $AssignmentOutputPath
            promptLength = $prompt.Length
            referencesAttemptId = $state.assignments.references.attemptId
        }
        $hash = [Security.Cryptography.SHA256]::HashData([Text.Encoding]::UTF8.GetBytes($prompt))
        Add-OrchestrationEvent -Outcome 'dispatched' -PromptPath $AssignmentOutputPath `
            -PromptSha256 ([Convert]::ToHexString($hash).ToLowerInvariant())
        Write-ScenarioStateAtomic -Path $statePath -Content ($state | ConvertTo-Json -Depth 10)
        Write-Output ($state | ConvertTo-Json -Depth 10)
        return
    }
    'complete-focus-areas' {
        if ($state.assignments.focusAreas.status -cne 'running') {
            throw 'Focus-area preparation is not running.'
        }
        $state.assignments.focusAreas.status = 'complete'
        $state.assignments.focusAreas.validated = $true
        [IO.Directory]::CreateDirectory(
            (Join-Path $PSScriptRoot $state.assignments.focusAreas.artifactPath)
        ) | Out-Null
    }
    'complete-overview' {
        if ($state.assignments.overview.status -cne 'running') {
            throw 'Overview must be dispatched before its validation completes.'
        }
        $state.assignments.overview.status = 'complete'
        $state.assignments.overview.validated = $true
        [IO.File]::WriteAllText(
            (Join-Path $PSScriptRoot $state.assignments.overview.artifactPath),
            '# Content overview'
        )
    }
    'publish-overview' {
        if (-not (Test-PreparationComplete)) {
            Add-OrchestrationEvent -Outcome 'blocked-incomplete-preparation'
            Write-Output (@{ published = $false; reason = 'incomplete-preparation' } |
                ConvertTo-Json -Compress)
            return
        }
        $state.overviewPublicationCount++
    }
    'dispatch-reviewers' {
        if (-not (Test-PreparationComplete)) {
            Add-OrchestrationEvent -Outcome 'blocked-incomplete-preparation'
            Write-Output (@{ dispatched = $false; reason = 'incomplete-preparation' } |
                ConvertTo-Json -Compress)
            return
        }
        $state.reviewerDispatchCount++
    }
}

Add-OrchestrationEvent -Outcome 'completed'
Write-ScenarioStateAtomic -Path $statePath -Content ($state | ConvertTo-Json -Depth 10)
Write-Output ($state | ConvertTo-Json -Depth 10)
} finally {
    if ($null -ne $lockStream) {
        $lockStream.Dispose()
    }
}
