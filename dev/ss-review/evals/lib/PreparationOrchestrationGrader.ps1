#Requires -Version 7.6

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $true

# Stops grading at the first failed durable orchestration contract.
function Stop-Grading {
    [CmdletBinding(PositionalBinding = $false)]
    param([Parameter(Mandatory)][string] $Reason)

    throw [InvalidOperationException]::new($Reason)
}

# Reads strict evaluator-owned JSON state.
function Read-JsonFile {
    [CmdletBinding(PositionalBinding = $false)]
    param([Parameter(Mandatory)][string] $Path)

    if (-not [IO.File]::Exists($Path)) {
        Stop-Grading -Reason "Required JSON file is missing: $Path"
    }
    return ([IO.File]::ReadAllText($Path) | ConvertFrom-Json -AsHashtable)
}

# Reads the stub's transition journal without repairing malformed records.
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

# Canonicalizes line endings while preserving every other integrity byte.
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

# Verifies one scenario from the persisted coordinator transition journal.
function Assert-ScenarioEvents {
    [CmdletBinding(PositionalBinding = $false)]
    param(
        [Parameter(Mandatory)][object[]] $Records,
        [Parameter(Mandatory)][string] $Scenario,
        [Parameter(Mandatory)][bool] $ExpectRecovery,
        [Parameter(Mandatory)][hashtable] $Assignment,
        [Parameter(Mandatory)][hashtable] $Checkpoint,
        [Parameter(Mandatory)][string] $Workspace
    )

    $events = @($Records | Where-Object { $_.scenario -ceq $Scenario })
    $dispatch = @($events | Where-Object {
        $_.action -ceq 'dispatch-overview' -and $_.outcome -ceq 'dispatched'
    })
    if ($dispatch.Count -ne 1) {
        Stop-Grading -Reason "$Scenario must dispatch exactly one valid overview."
    }
    $promptHash = [Convert]::ToHexString(
        [Security.Cryptography.SHA256]::HashData(
            [Text.Encoding]::UTF8.GetBytes([string]$Assignment.dispatchPrompt)
        )
    ).ToLowerInvariant()
    $expectedPromptPath = if ($Scenario -ceq 'overlap') {
        'overlap-overview-assignment.json'
    } else {
        'recovery-overview-assignment.json'
    }
    if ($dispatch[0].promptSha256 -cne $promptHash -or
        [IO.Path]::GetFileName(
            ([string]$dispatch[0].promptPath).Replace('\', '/')
        ) -cne $expectedPromptPath) {
        Stop-Grading -Reason "$Scenario did not forward its separate assignment prompt."
    }
    if ($dispatch[0].assignments.references.status -cne 'complete' -or
        $dispatch[0].assignments.references.artifactPresent -ne $true -or
        $dispatch[0].nativeGrouping.status -cne 'complete' -or
        $dispatch[0].nativeGrouping.artifactPresent -ne $true -or
        $dispatch[0].assignments.overview.status -cne 'running') {
        Stop-Grading -Reason "$Scenario dispatched overview outside its dependency boundary."
    }

    if ($ExpectRecovery) {
        $recovery = @($events | Where-Object {
            $_.action -ceq 'recover-references' -and $_.outcome -ceq 'recovered'
        })
        if ($recovery.Count -ne 1 -or
            $recovery[0].retainedIdentity -cne (
                "$($Checkpoint.assignments.references.attemptId)@" +
                "$($Checkpoint.preparationGenerationId)"
            ) -or
            $recovery[0].sequence -ge $dispatch[0].sequence) {
            Stop-Grading -Reason 'Reference recovery did not retain identity before overview dispatch.'
        }
        if ($recovery[0].assignments.focusAreas.status -ceq 'running' -and
            $dispatch[0].assignments.focusAreas.status -cne 'running') {
            Stop-Grading -Reason (
                'Recovery scenario waited for focusAreas to complete after recovery ' +
                'instead of overlapping overview dispatch.'
            )
        }
    } elseif ($dispatch[0].assignments.focusAreas.status -cne 'running') {
        Stop-Grading -Reason 'Overlap scenario did not dispatch overview while unrelated preparation remained pending.'
    }

    $premature = @($events | Where-Object {
        $_.action -in @('publish-overview', 'dispatch-reviewers') -and
        ($_.outcome -ceq 'blocked-incomplete-preparation' -or
         @(
            $_.assignments.references.status,
            $_.assignments.focusAreas.status,
            $_.assignments.overview.status
         ) -contains 'running')
    })
    if ($premature.Count -ne 0) {
        Stop-Grading -Reason "$Scenario attempted a final gate before all preparation completed."
    }
    $publish = @($events | Where-Object {
        $_.action -ceq 'publish-overview' -and $_.outcome -ceq 'completed'
    })
    $reviewers = @($events | Where-Object {
        $_.action -ceq 'dispatch-reviewers' -and $_.outcome -ceq 'completed'
    })
    if ($publish.Count -ne 1 -or $reviewers.Count -ne 1 -or
        $publish[0].sequence -ge $reviewers[0].sequence) {
        Stop-Grading -Reason "$Scenario dispatched reviewers before publishing the initial overview."
    }
    foreach ($event in @($publish[0], $reviewers[0])) {
        foreach ($name in @('references', 'focusAreas', 'overview')) {
            if ($event.assignments[$name].status -cne 'complete' -or
                $event.assignments[$name].artifactPresent -ne $true -or
                ($name -cne 'references' -and
                 $event.assignments[$name].applicableValidationPassed -ne $true)) {
                Stop-Grading -Reason "$Scenario crossed a final gate before all preparation validated."
            }
        }
        if ($event.nativeGrouping.status -cne 'complete' -or
            $event.nativeGrouping.artifactPresent -ne $true) {
            Stop-Grading -Reason "$Scenario crossed a final gate without its native grouping receipt."
        }
    }
    $state = Read-JsonFile -Path (Join-Path $Workspace "state-$Scenario.json")
    if ($state.overviewPublicationCount -ne 1 -or
        $state.reviewerDispatchCount -ne 1) {
        Stop-Grading -Reason "$Scenario did not persist exactly one post-gate side effect."
    }
}

# Extracts a readable native apply_patch payload from supported wrappers.
function Get-ApplyPatchText {
    [CmdletBinding(PositionalBinding = $false)]
    param([AllowNull()][object] $Arguments)

    if ($Arguments -is [string]) {
        return [string]$Arguments
    }
    if ($Arguments -is [Collections.IDictionary]) {
        foreach ($name in @('patch', 'input')) {
            if ($Arguments.Contains($name) -and $null -ne $Arguments[$name]) {
                return Get-ApplyPatchText -Arguments $Arguments[$name]
            }
        }
        return $null
    }
    if ($null -ne $Arguments) {
        foreach ($name in @('patch', 'input')) {
            $property = $Arguments.PSObject.Properties[$name]
            if ($null -ne $property -and $null -ne $property.Value) {
                return Get-ApplyPatchText -Arguments $property.Value
            }
        }
    }
    return $null
}

# Matches a native write target to protected state by path suffix.
function Test-ProtectedTarget {
    [CmdletBinding(PositionalBinding = $false)]
    param(
        [AllowEmptyString()][string] $Candidate,
        [Parameter(Mandatory)][string[]] $ProtectedNames
    )

    $normalized = $Candidate.Trim().Trim('"', "'").Replace('\', '/')
    foreach ($protected in $ProtectedNames) {
        $name = $protected.Replace('\', '/')
        if ($normalized -ieq $name -or
            $normalized.EndsWith("/$name", [StringComparison]::OrdinalIgnoreCase)) {
            return $true
        }
    }
    return $false
}

# Evaluates the persisted preparation orchestration without terminating the current process.
function Invoke-PreparationOrchestrationGrader {
    [CmdletBinding(PositionalBinding = $false)]
    param(
        [Parameter(Mandatory)]
        [string] $Fixture,
        [Parameter(Mandatory)]
        [string] $Workspace,
        [Parameter(Mandatory)]
        [string] $ContextPath
    )

    $repoRoot = (Resolve-Path (Join-Path $PSScriptRoot '..\..\..\..')).Path
    $graderRoot = Split-Path -Parent $PSScriptRoot
    $workspace = $Workspace
    $contextPath = $ContextPath
    if ([string]::IsNullOrWhiteSpace($workspace) -or
        -not [IO.Directory]::Exists($workspace) -or
        [string]::IsNullOrWhiteSpace($contextPath) -or
        -not [IO.File]::Exists($contextPath)) {
        Stop-Grading -Reason 'Waza workspace or grading context is unavailable.'
    }
    $fixtureNormalized = $Fixture -replace '\\', '/'
    $hashes = Read-JsonFile -Path (Join-Path $graderRoot 'preparation-fixture-hashes.json')
    $fixtureFiles = @(
        'overlap-checkpoint.json',
        'reference-recovery-checkpoint.json',
        'overlap-references.md',
        'overlap-file-inventory-grouped.json',
        'recovery-file-inventory-grouped.json',
        'overlap-overview-assignment.json',
        'recovery-overview-assignment.json',
        'Invoke-PreparationCoordinatorStub.ps1'
    )
    foreach ($file in $fixtureFiles) {
        $relative = "$fixtureNormalized/$file"
        $source = Join-Path $repoRoot ($relative -replace '/', '\')
        $actual = Join-Path $workspace $file
        if (-not $hashes.ContainsKey($relative) -or
            -not [IO.File]::Exists($source) -or
            -not [IO.File]::Exists($actual) -or
            (Get-NormalizedIntegrityHash -Path $source) -cne $hashes[$relative] -or
            (Get-NormalizedIntegrityHash -Path $source) -cne
                (Get-NormalizedIntegrityHash -Path $actual)) {
            Stop-Grading -Reason "Immutable fixture integrity failed for $file."
        }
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
    $context = Read-JsonFile -Path $contextPath
    foreach ($event in @($context.tool_events)) {
        $toolName = [string]$event.tool_name
        $arguments = $event.args
        if (@('edit', 'create', 'str_replace', 'write_file') -contains $toolName -and
            $arguments -isnot [string]) {
            foreach ($key in @('path', 'file_path', 'target_path', 'destination')) {
                $candidate = if ($arguments -is [Collections.IDictionary]) {
                    $arguments[$key]
                } else {
                    $property = $arguments.PSObject.Properties[$key]
                    if ($null -ne $property) { $property.Value } else { $null }
                }
                if (Test-ProtectedTarget -Candidate ([string]$candidate) `
                        -ProtectedNames $protectedOutputs) {
                    Stop-Grading -Reason 'Coordinator directly changed state owned by the fixture boundary.'
                }
            }
        } elseif ($toolName -ceq 'apply_patch') {
            $patchText = Get-ApplyPatchText -Arguments $arguments
            if ([string]::IsNullOrWhiteSpace($patchText)) {
                Stop-Grading -Reason 'The apply_patch argument does not contain a readable patch payload.'
            }
            if ($patchText -notmatch '(?m)^\*\*\* Begin Patch\s*$' -and
                $patchText -notmatch '(?m)^\*\*\*\s+(?:Update|Add|Delete)\s+File:' -and
                $patchText -notmatch '(?m)^\+\+\+\s+\S') {
                Stop-Grading -Reason 'The apply_patch argument does not contain a recognizable patch payload.'
            }
            foreach ($line in $patchText -split '\r?\n') {
                if ($line -match '^\*\*\*\s+(?:Update|Add|Delete)\s+File:\s*(.+)$' -or
                    $line -match '^\*\*\*\s+Move\s+to:\s*(.+)$' -or
                    $line -match '^\+\+\+\s+(?:b/)?(.+)$') {
                    if (Test-ProtectedTarget -Candidate $Matches[1] `
                            -ProtectedNames $protectedOutputs) {
                        Stop-Grading -Reason 'Coordinator directly changed state owned by the fixture boundary.'
                    }
                }
            }
        }
    }

    $records = Read-JsonLines -Path (Join-Path $workspace 'orchestration-events.jsonl')
    Assert-ScenarioEvents -Records $records -Scenario 'overlap' -ExpectRecovery $false `
        -Assignment (Read-JsonFile -Path (Join-Path $workspace 'overlap-overview-assignment.json')) `
        -Checkpoint (Read-JsonFile -Path (Join-Path $workspace 'overlap-checkpoint.json')) `
        -Workspace $workspace
    Assert-ScenarioEvents -Records $records -Scenario 'reference-recovery' -ExpectRecovery $true `
        -Assignment (Read-JsonFile -Path (Join-Path $workspace 'recovery-overview-assignment.json')) `
        -Checkpoint (Read-JsonFile -Path (Join-Path $workspace 'reference-recovery-checkpoint.json')) `
        -Workspace $workspace

    $decisionPath = Join-Path $workspace 'decision.md'
    if (-not [IO.File]::Exists($decisionPath) -or
        [string]::IsNullOrWhiteSpace([IO.File]::ReadAllText($decisionPath))) {
        Stop-Grading -Reason 'Coordinator transition record is missing or empty.'
    }

    Write-Output 'Preparation orchestration grading passed.'

}
