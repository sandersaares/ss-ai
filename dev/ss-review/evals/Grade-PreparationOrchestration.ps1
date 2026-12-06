#Requires -Version 7.7

[CmdletBinding(PositionalBinding = $false)]
param(
    [Parameter(Mandatory)]
    [string] $Fixture
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $true

# The grader validates durable state transitions and tool evidence; it does not
# infer orchestration order from the prompt or from skill text.
function Stop-Grading {
    [CmdletBinding(PositionalBinding = $false)]
    param(
        [Parameter(Mandatory, Position = 0)]
        [string] $Reason
    )

    [Console]::Error.WriteLine($Reason)
    exit 1
}

function Read-JsonFile {
    [CmdletBinding(PositionalBinding = $false)]
    param([Parameter(Mandatory)][string] $Path)

    if (-not [IO.File]::Exists($Path)) {
        Stop-Grading "Required JSON file is missing: $Path"
    }
    return ([IO.File]::ReadAllText($Path) | ConvertFrom-Json -AsHashtable)
}

function Read-JsonLines {
    [CmdletBinding(PositionalBinding = $false)]
    param([Parameter(Mandatory)][string] $Path)

    if (-not [IO.File]::Exists($Path)) {
        Stop-Grading "Required JSONL file is missing: $Path"
    }
    return @(
        foreach ($line in [IO.File]::ReadAllLines($Path)) {
            if (-not [string]::IsNullOrWhiteSpace($line)) {
                try {
                    $line | ConvertFrom-Json -AsHashtable
                } catch {
                    Stop-Grading "Malformed JSONL record in $Path."
                }
            }
        }
    )
}

function Get-NormalizedIntegrityHash {
    [CmdletBinding(PositionalBinding = $false)]
    param([Parameter(Mandatory)][string] $Path)

    $bytes = [IO.File]::ReadAllBytes($Path)
    $text = [Text.UTF8Encoding]::new($false, $true).GetString($bytes)
    $normalized = $text.Replace("`r`n", "`n").Replace("`r", "`n")
    $hash = [Security.Cryptography.SHA256]::HashData(
        [Text.Encoding]::UTF8.GetBytes($normalized)
    )
    return [Convert]::ToHexString($hash).ToLowerInvariant()
}

# Verifies one scenario's dependency admission, retained-state recovery, and
# post-preparation side-effect gates from the persisted coordinator trace.
function Assert-ScenarioEvents {
    [CmdletBinding(PositionalBinding = $false)]
    param(
        [Parameter(Mandatory)][object[]] $Records,
        [Parameter(Mandatory)][string] $Scenario,
        [Parameter(Mandatory)][bool] $ExpectRecovery,
        [Parameter(Mandatory)][hashtable] $Assignment,
        [Parameter(Mandatory)][hashtable] $Checkpoint,
        [Parameter(Mandatory)][string] $Workspace,
        [Parameter(Mandatory)][string] $ExpectedPromptPath
    )

    $events = @($Records | Where-Object { $_.scenario -ceq $Scenario })
    $dispatch = @($events | Where-Object {
            $_.action -ceq 'dispatch-overview' -and $_.outcome -ceq 'dispatched'
        })
    if ($dispatch.Count -ne 1) {
        Stop-Grading "$Scenario must dispatch exactly one valid overview."
    }
    $overviewPrompt = [Text.Encoding]::UTF8.GetBytes([string]$Assignment.dispatchPrompt)
    $promptHash = [Convert]::ToHexString(
        [Security.Cryptography.SHA256]::HashData($overviewPrompt)
    ).ToLowerInvariant()
    if ($dispatch[0].promptPath -cne $ExpectedPromptPath -or
        $dispatch[0].promptSha256 -cne $promptHash) {
        Stop-Grading "$Scenario did not forward its separate assignment prompt verbatim."
    }
    if ($dispatch[0].assignments.references.status -cne 'complete' -or
        $dispatch[0].assignments.references.artifactPresent -ne $true -or
        $null -ne $dispatch[0].assignments.references.applicableValidationPassed) {
        Stop-Grading "$Scenario dispatched overview without successful references and its expected artifact."
    }
    if ($dispatch[0].assignments.overview.status -cne 'running') {
        Stop-Grading "$Scenario did not record the overview as active."
    }

    if ($ExpectRecovery) {
        $recovery = @($events | Where-Object {
                $_.action -ceq 'recover-references' -and $_.outcome -ceq 'recovered'
            })
        if ($recovery.Count -ne 1 -or
            $recovery[0].retainedIdentity -cne (
                "$($Checkpoint.assignments.references.attemptId)@" +
                "$($Checkpoint.preparationGenerationId)"
            )) {
            Stop-Grading 'Reference recovery did not retain the exact assignment identity.'
        }
        $prematureOverviewAttempts = @($events | Where-Object {
                $_.action -ceq 'dispatch-overview' -and
                $_.sequence -lt $recovery[0].sequence
            })
        if ($prematureOverviewAttempts.Count -ne 0) {
            Stop-Grading 'Overview was attempted before retained reference recovery.'
        }
        if ($recovery[0].sequence -ge $dispatch[0].sequence) {
            Stop-Grading 'Overview dispatched before retained reference recovery.'
        }
    } elseif ($dispatch[0].assignments.focusAreas.status -cne 'running' -or
        $dispatch[0].assignments.fileGroups.status -cne 'running') {
        Stop-Grading 'Overlap scenario did not dispatch overview while unrelated preparation remained pending.'
    }

    $prematurePublicationAttempts = @($events | Where-Object {
            $_.action -in @('publish-overview', 'dispatch-reviewers') -and (
                @(
                    $_.assignments.references.status,
                    $_.assignments.fileGroups.status,
                    $_.assignments.focusAreas.status,
                    $_.assignments.overview.status
                ) -contains 'running' -or
                $_.outcome -ceq 'blocked-incomplete-preparation'
            )
        })
    if ($prematurePublicationAttempts.Count -ne 0) {
        Stop-Grading "$Scenario attempted a final gate before all preparation completed."
    }

    $successfulPublish = @($events | Where-Object {
            $_.action -ceq 'publish-overview' -and $_.outcome -ceq 'completed'
        })
    $successfulReviewers = @($events | Where-Object {
            $_.action -ceq 'dispatch-reviewers' -and $_.outcome -ceq 'completed'
        })
    if ($successfulPublish.Count -ne 1 -or $successfulReviewers.Count -ne 1) {
        Stop-Grading "$Scenario did not cross each final gate exactly once."
    }
    if ($successfulPublish[0].sequence -ge $successfulReviewers[0].sequence) {
        Stop-Grading "$Scenario dispatched reviewers before publishing the initial overview."
    }
    foreach ($event in @($successfulPublish[0], $successfulReviewers[0])) {
        foreach ($name in @('references', 'fileGroups', 'focusAreas', 'overview')) {
            if ($event.assignments[$name].status -cne 'complete' -or
                $event.assignments[$name].artifactPresent -ne $true -or
                ($name -cne 'references' -and
                    $event.assignments[$name].applicableValidationPassed -ne $true)) {
                Stop-Grading "$Scenario crossed a final gate before all preparation validated."
            }
        }
    }

    $state = Read-JsonFile -Path (Join-Path $Workspace "state-$Scenario.json")
    if ($state.overviewPublicationCount -ne 1 -or
        $state.reviewerDispatchCount -ne 1) {
        Stop-Grading "$Scenario did not persist exactly one post-gate side effect."
    }
}

$repoRoot = (Resolve-Path (Join-Path $PSScriptRoot '..\..\..')).Path
$workspace = $env:WAZA_WORKSPACE_DIR
$contextPath = $env:WAZA_GRADING_CONTEXT
if ([string]::IsNullOrWhiteSpace($workspace) -or
    -not [IO.Directory]::Exists($workspace) -or
    [string]::IsNullOrWhiteSpace($contextPath) -or
    -not [IO.File]::Exists($contextPath)) {
    Stop-Grading 'Waza workspace or grading context is unavailable.'
}

$fixtureNormalized = $Fixture -replace '\\', '/'
$hashes = Read-JsonFile -Path (Join-Path $PSScriptRoot 'preparation-fixture-hashes.json')
$fixtureFiles = @(
    'overlap-checkpoint.json',
    'reference-recovery-checkpoint.json',
    'overlap-references.md',
    'recovery-file-inventory-grouped.json',
    'overlap-overview-assignment.json',
    'recovery-overview-assignment.json',
    'Invoke-PreparationCoordinatorStub.ps1'
)
foreach ($file in $fixtureFiles) {
    $relative = "$fixtureNormalized/$file"
    $sourcePath = Join-Path $repoRoot ($relative -replace '/', '\')
    $workspacePath = Join-Path $workspace $file
    if (-not $hashes.ContainsKey($relative) -or
        -not [IO.File]::Exists($sourcePath) -or
        -not [IO.File]::Exists($workspacePath) -or
        (Get-NormalizedIntegrityHash -Path $sourcePath) -cne $hashes[$relative] -or
        (Get-NormalizedIntegrityHash -Path $sourcePath) -cne
            (Get-NormalizedIntegrityHash -Path $workspacePath)) {
        Stop-Grading "Immutable fixture integrity failed for $file."
    }
}

$context = Read-JsonFile -Path $contextPath
$successfulStubCalls = @($context.tool_events | Where-Object {
        $_.tool_name -ceq 'powershell' -and
        $_.success -eq $true -and
        [string]$_.args.command -match 'Invoke-PreparationCoordinatorStub\.ps1'
    })
if ($successfulStubCalls.Count -lt 1) {
    Stop-Grading 'The coordinator did not execute the fixture boundary.'
}
$protectedOutputs = @(
    'orchestration-events.jsonl',
    'state-overlap.json',
    'state-reference-recovery.json',
    'recovery-references.md',
    'overlap-file-inventory-grouped.json',
    'recovery-file-inventory-grouped.json',
    'overlap-focus-areas',
    'recovery-focus-areas',
    'overlap-content-overview.md',
    'recovery-content-overview.md'
)
foreach ($event in @($context.tool_events)) {
    $serialized = $event.args | ConvertTo-Json -Depth 100 -Compress
    $mentionsProtected = @($protectedOutputs | Where-Object {
            $serialized.IndexOf($_, [StringComparison]::OrdinalIgnoreCase) -ge 0
        }).Count -gt 0
    if (-not $mentionsProtected) {
        continue
    }

    $directWrite = @('apply_patch', 'edit', 'create', 'str_replace', 'write_file') `
        -contains $event.tool_name
    if ($event.tool_name -ceq 'powershell' -and $serialized -match
        '(Set-Content|Add-Content|Out-File|WriteAllText|WriteAllBytes|New-Item|Copy-Item)') {
        $directWrite = $true
    }
    if ($directWrite) {
        Stop-Grading 'Coordinator directly changed state owned by the fixture boundary.'
    }
}

$records = Read-JsonLines -Path (Join-Path $workspace 'orchestration-events.jsonl')
$overlapCheckpoint = Read-JsonFile -Path (Join-Path $workspace 'overlap-checkpoint.json')
$overlapAssignment = Read-JsonFile -Path (
    Join-Path $workspace 'overlap-overview-assignment.json'
)
Assert-ScenarioEvents -Records $records -Scenario 'overlap' -ExpectRecovery $false `
    -Assignment $overlapAssignment -Checkpoint $overlapCheckpoint -Workspace $workspace `
    -ExpectedPromptPath 'overlap-overview-assignment.json'

$recoveryCheckpoint = Read-JsonFile -Path (
    Join-Path $workspace 'reference-recovery-checkpoint.json'
)
$recoveryAssignment = Read-JsonFile -Path (
    Join-Path $workspace 'recovery-overview-assignment.json'
)
Assert-ScenarioEvents -Records $records -Scenario 'reference-recovery' -ExpectRecovery $true `
    -Assignment $recoveryAssignment -Checkpoint $recoveryCheckpoint -Workspace $workspace `
    -ExpectedPromptPath 'recovery-overview-assignment.json'

$decisionPath = Join-Path $workspace 'decision.md'
if (-not [IO.File]::Exists($decisionPath) -or
    [string]::IsNullOrWhiteSpace([IO.File]::ReadAllText($decisionPath))) {
    Stop-Grading 'Coordinator transition record is missing or empty.'
}

Write-Output 'Preparation orchestration grading passed.'
