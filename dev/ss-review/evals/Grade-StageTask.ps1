#Requires -Version 7.6

<#
.SYNOPSIS
    Grades real native review state.
#>
[CmdletBinding(PositionalBinding = $false)]
param(
    [Parameter(Mandatory)]
    [ValidateSet('phase3-dedup')]
    [string] $Kind,

    [Parameter(Mandatory)]
    [string] $Fixture,

    [Parameter(ValueFromPipeline)]
    [AllowNull()]
    [object] $UnusedStdin
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $true

function Read-Json {
    [CmdletBinding(PositionalBinding = $false)]
    param([Parameter(Mandatory)][string] $Path)

    if (-not [IO.File]::Exists($Path)) {
        throw "Required native JSON file is missing: $Path"
    }
    return [IO.File]::ReadAllText($Path) | ConvertFrom-Json -AsHashtable
}

function Assert-Artifact {
    [CmdletBinding(PositionalBinding = $false)]
    param(
        [Parameter(Mandatory)]
        [bool] $Condition,

        [Parameter(Mandatory)]
        [string] $Message
    )

    if (-not $Condition) {
        throw $Message
    }
}

# Reads the native candidate-validation receipt from its optional evaluator file
# or from the successful CLI event's stdout.
function Test-NativeCandidateValidationEvidence {
    [CmdletBinding(PositionalBinding = $false)]
    param(
        [Parameter(Mandatory)][string] $Path,
        [Parameter(Mandatory)][System.Collections.IDictionary] $Context
    )

    if ([IO.File]::Exists($Path)) {
        $persisted = Read-Json -Path $Path
        return [string]$persisted.status -ceq 'Valid'
    }

    foreach ($event in @($Context.tool_events)) {
        if (-not $event.success) {
            continue
        }
        $command = [string](Get-ReviewToolArgument `
            -Arguments $event.args -Name 'command')
        if ($command -notmatch
            '(?i)\bworkflow\s+validate-candidates\b') {
            continue
        }
        $text = Get-ReviewWorkerResultText -Event $event
        $candidates = @($text) + @($text -split '\r?\n' | Select-Object -Unique)
        foreach ($candidate in $candidates) {
            if ($candidate -notmatch '^\s*\{') {
                continue
            }
            try {
                $validation = $candidate | ConvertFrom-Json -AsHashtable
                if ([string]$validation.status -ceq 'Valid') {
                    return $true
                }
            } catch {
                continue
            }
        }
    }
    return $false
}

$workspace = $env:WAZA_WORKSPACE_DIR
if ([string]::IsNullOrWhiteSpace($workspace) -or -not [IO.Directory]::Exists($workspace)) {
    throw 'Waza workspace is unavailable.'
}
$delegatedKinds = @('phase3-dedup')
$reviewContext = $null
if ($Kind -cin $delegatedKinds) {
    if ([string]::IsNullOrWhiteSpace($env:WAZA_GRADING_CONTEXT) -or
        -not [IO.File]::Exists($env:WAZA_GRADING_CONTEXT)) {
        throw 'The delegated stage grader requires Waza tool-event context.'
    }
    $reviewContext = Read-Json -Path $env:WAZA_GRADING_CONTEXT
    $checkout = [IO.Path]::GetFullPath((Join-Path $PSScriptRoot '..\..\..'))
    . (Join-Path $checkout 'dev\ss-review\evals\lib\SelfReviewEvidence.ps1')
}

switch ($Kind) {
    'phase3-dedup' {
        $preparedFixture = [IO.Path]::GetFullPath($Fixture)
        $state = if ([IO.Directory]::Exists($preparedFixture)) {
            Join-Path $preparedFixture 'review-state'
        } else {
            Join-Path $workspace 'review-state'
        }
        $candidates = Read-Json -Path (Join-Path $state 'merge-candidates.json')
        $index = Read-Json -Path (Join-Path $state 'finding-index.json')
        Assert-Artifact `
            -Condition (Test-NativeCandidateValidationEvidence `
                -Path (Join-Path $state 'candidate-validation.json') `
                -Context $reviewContext) `
            -Message 'The native duplicate candidates were not validated.'
        $findings = Read-Json -Path (Join-Path $state 'findings.json')
        Assert-Artifact `
            -Condition (@($findings.findings).Count -eq 2 -and
                @($index.findings).Count -eq 3 -and
                @($candidates.clusters).Count -eq 1) `
            -Message 'Native consolidation did not merge only the duplicate cluster.'
        $duplicateIds = @($index.findings | Where-Object {
            $title = if ($_.ContainsKey('finding')) {
                [string]$_.finding.title
            } else {
                [string]$_.title
            }
            $title -in @(
                'Record the replaced cache entry',
                'Preserve replacement provenance'
            )
        } | ForEach-Object id)
        $distinctId = @($index.findings | Where-Object {
            $title = if ($_.ContainsKey('finding')) {
                [string]$_.finding.title
            } else {
                [string]$_.title
            }
            $title -ceq 'Distinguish a cache miss'
        } | ForEach-Object id)
        Assert-Artifact `
            -Condition ($duplicateIds.Count -eq 2 -and $distinctId.Count -eq 1) `
            -Message 'The Phase 2 checkpoint does not identify the expected duplicate and distinct findings.'
        $merged = @($findings.findings | Where-Object {
            @(Compare-Object $duplicateIds @($_.sourceFindingIds) `
                -CaseSensitive).Count -eq 0
        })
        Assert-Artifact `
            -Condition ($merged.Count -eq 1) `
            -Message 'The consolidated artifact does not retain both duplicate source IDs.'
        Assert-Artifact `
            -Condition (@($findings.findings | Where-Object {
                @($_.sourceFindingIds) -contains $distinctId[0]
            }).Count -eq 1) `
            -Message 'The distinct finding was not preserved.'
        $assignmentPaths = @(
            Get-ChildItem -LiteralPath $state `
                -Recurse -Force -File -Filter 'assignment.json' |
                Where-Object {
                    $assignment = Read-Json -Path $_.FullName
                    [string]$assignment.phase -ceq 'adjudicate'
                }
        )
        $assignedClusterIndices = @(
            $assignmentPaths | ForEach-Object {
                $assignment = Read-Json -Path $_.FullName
                Assert-Artifact `
                    -Condition ([string]$assignment.phase -ceq 'adjudicate' -and
                        @($assignment.clusterIndices).Count -gt 0) `
                    -Message 'A Phase 3 assignment does not identify an adjudication cluster.'
                @($assignment.clusterIndices)
            }
        )
        Assert-Artifact `
            -Condition (
                $null -eq (Compare-Object `
                    @(0..(@($candidates.clusters).Count - 1)) `
                    $assignedClusterIndices -CaseSensitive)
            ) `
            -Message 'Phase 3 assignments do not cover every candidate cluster exactly once.'

        $adjudicationReceiptIndices = @(
            for ($eventIndex = 0;
                $eventIndex -lt @($reviewContext.tool_events).Count;
                $eventIndex++) {
                $event = $reviewContext.tool_events[$eventIndex]
                if ($event.success -ne $true) {
                    continue
                }
                $eventReceipts = @(Get-ReviewWorkerAssignmentReceipts `
                    -Events @($event) | Where-Object {
                        [string]$assignmentPath = $_.assignmentPath
                        @($assignmentPaths | Where-Object {
                            Test-ReviewPathIdentity $assignmentPath $_.FullName
                        }).Count -gt 0
                    })
                if ($eventReceipts.Count -gt 0) {
                    $eventIndex
                }
            }
        )
        Assert-Artifact `
            -Condition ($adjudicationReceiptIndices.Count -eq 1) `
            -Message 'Phase 3 does not contain one native adjudication preparation receipt.'
        $adjudicationReceiptIndex = [int]$adjudicationReceiptIndices[0]
        $directProposalEvents = if ($adjudicationReceiptIndex -gt 0) {
            @($reviewContext.tool_events[0..($adjudicationReceiptIndex - 1)])
        } else {
            @()
        }
        Assert-ReviewManagedTurnZeroDispatch `
            -Events @($directProposalEvents) `
            -AgentType 'ss-review-prep' `
            -ExpectedCount 1 `
            -AllowReceiptFreeDirectDispatch
        Assert-ReviewManagedTurnZeroDispatch `
            -Events @($reviewContext.tool_events[
                $adjudicationReceiptIndex..(@($reviewContext.tool_events).Count - 1)
            ]) `
            -AgentType 'ss-review-prep' `
            -ExpectedCount $assignmentPaths.Count `
            -AssignmentPaths @($assignmentPaths.FullName)
    }

}

Write-Output "$Kind grading passed."
