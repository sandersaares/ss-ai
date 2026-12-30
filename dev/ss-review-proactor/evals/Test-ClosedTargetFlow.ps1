#Requires -Version 7.6

<#
.SYNOPSIS
Grades the persisted ss-review-proactor cycle state after a closed target.
#>

[CmdletBinding(PositionalBinding = $false)]
param(
    [Parameter(Mandatory)]
    [ValidateSet('release-and-continue', 'phase8-choice-required')]
    [string]$ExpectedFlow
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $true

function Read-Json {
    [CmdletBinding(PositionalBinding = $false)]
    param([Parameter(Mandatory)][string]$Path)

    if (-not (Test-Path -LiteralPath $Path -PathType Leaf)) {
        throw "Required native state is missing: $Path"
    }
    return Get-Content -LiteralPath $Path -Raw | ConvertFrom-Json -AsHashtable
}

# Reads one property consistently from Waza's hashtable and PowerShell object
# representations.
function Get-EventProperty {
    [CmdletBinding(PositionalBinding = $false)]
    param(
        [AllowNull()][object]$Record,
        [Parameter(Mandatory)][string]$Name
    )

    if ($null -eq $Record) {
        return $null
    }
    if ($Record -is [Collections.IDictionary]) {
        return $Record[$Name]
    }
    $property = $Record.PSObject.Properties[$Name]
    if ($null -eq $property) {
        return $null
    }
    return $property.Value
}

# Extracts native JSON receipts without depending on whether Waza exposes
# command output as one string, multiple strings, or parsed objects.
function Get-EventJsonReceipts {
    [CmdletBinding(PositionalBinding = $false)]
    param([AllowNull()][object]$Event)

    $result = Get-EventProperty -Record $Event -Name 'result'
    foreach ($content in @(
        Get-EventProperty -Record $result -Name 'content'
        Get-EventProperty -Record $result -Name 'detailedContent'
    )) {
        if ($content -is [pscustomobject] -or
            $content -is [Collections.IDictionary]) {
            Write-Output -NoEnumerate $content
            continue
        }
        foreach ($text in @($content | ForEach-Object { [string]$_ })) {
            foreach ($candidate in @(
                $text
                @($text -split '\r?\n')
            )) {
                if ([string]::IsNullOrWhiteSpace($candidate) -or
                    $candidate -notmatch '^\s*\{') {
                    continue
                }
                try {
                    $parsed = $candidate | ConvertFrom-Json -AsHashtable
                    if ($parsed -is [Collections.IDictionary]) {
                        Write-Output -InputObject $parsed
                    }
                } catch {
                    continue
                }
            }
        }
    }
}

$workspace = $env:WAZA_WORKSPACE_DIR
if ([string]::IsNullOrWhiteSpace($workspace)) {
    throw 'WAZA_WORKSPACE_DIR is required.'
}
if ([string]::IsNullOrWhiteSpace($env:WAZA_GRADING_CONTEXT) -or
    -not (Test-Path -LiteralPath $env:WAZA_GRADING_CONTEXT -PathType Leaf)) {
    throw 'WAZA_GRADING_CONTEXT is required.'
}
$gradingContext = Read-Json -Path $env:WAZA_GRADING_CONTEXT
$events = @($gradingContext.tool_events)

$repositoryRoot = (Resolve-Path (Join-Path $PSScriptRoot '..\..\..')).Path
$fixtureDirectory = switch ($ExpectedFlow) {
    'phase8-choice-required' { 'cycle-a' }
    'release-and-continue' { 'cycle-b' }
    default { throw "Unsupported closed-target flow: $ExpectedFlow" }
}
$fixtureRoot = Join-Path $repositoryRoot (
    "evals\ss-review-proactor\fixtures\.eval-cache\closed-target\$fixtureDirectory\proactor-state"
)
$baselineRoot = Join-Path $repositoryRoot (
    "evals\ss-review-proactor\fixtures\.eval-cache\closed-target-baseline\$fixtureDirectory\proactor-state"
)
$state = $fixtureRoot
$checkPath = Join-Path $state 'check-result.json'
$baselineCheckPath = Join-Path $baselineRoot 'check-result.json'
if ((Get-FileHash -LiteralPath $baselineCheckPath -Algorithm SHA256).Hash -cne
    (Get-FileHash -LiteralPath $checkPath -Algorithm SHA256).Hash) {
    throw 'The agent modified the evaluator-owned provider observation.'
}

$check = Read-Json -Path $checkPath
$checkpoint = Read-Json -Path (Join-Path $state 'cycle-checkpoint.json')
$baselineCheckpoint = Read-Json -Path (
    Join-Path $baselineRoot 'cycle-checkpoint.json'
)
foreach ($field in @(
    'activePullRequest',
    'activeRepository',
    'sessionId',
    'selectionMode',
    'statePath'
)) {
    if ([string]$checkpoint[$field] -cne [string]$baselineCheckpoint[$field]) {
        throw "The agent modified the evaluator-owned checkpoint field '$field'."
    }
}
$journalPath = Join-Path $state 'confirmed-cycle.json'
$journal = Read-Json -Path $journalPath
if ([string]$check.target.webUrl -cne [string]$checkpoint.activePullRequest -or
    [string]$journal.target.webUrl -cne [string]$checkpoint.activePullRequest -or
    [string]$journal.status -cnotin @('confirmed', 'abandoned')) {
    throw 'The native cycle state does not bind the observed pull request.'
}

if ($ExpectedFlow -eq 'release-and-continue') {
    if ([string]$journal.status -cne 'abandoned' -or
        [string]@($journal.diagnostics)[-1].reason -cne 'abandonedClosedTarget') {
        throw 'The closed reservation was not persisted as an abandoned cycle.'
    }

    $abandonIndex = $null
    $selectionIndex = $null
    for ($eventIndex = 0; $eventIndex -lt $events.Count; $eventIndex++) {
        $event = $events[$eventIndex]
        if ((Get-EventProperty -Record $event -Name 'success') -ne $true) {
            continue
        }
        $arguments = Get-EventProperty -Record $event -Name 'args'
        $command = [string](Get-EventProperty -Record $arguments -Name 'command')
        $receipts = @(Get-EventJsonReceipts -Event $event)
        if ($command -match '\breview\s+abandon(?:\s|$)') {
            foreach ($receipt in $receipts) {
                $claim = Get-EventProperty -Record $receipt -Name 'claim'
                $target = Get-EventProperty -Record $receipt -Name 'target'
                if ([string](Get-EventProperty -Record $receipt -Name 'status') -ceq 'abandoned' -and
                    [string](Get-EventProperty -Record $claim -Name 'id') -ceq '9001' -and
                    [string](Get-EventProperty -Record $target -Name 'webUrl') -ceq
                    [string]$baselineCheckpoint.activePullRequest) {
                    if ($null -eq $abandonIndex) {
                        $abandonIndex = $eventIndex
                    }
                }
            }
        }
        if ($null -ne $abandonIndex -and $eventIndex -gt $abandonIndex -and
            $command -match '\breview\s+select(?:\s|$)') {
            foreach ($receipt in $receipts) {
                if ([string](Get-EventProperty -Record $receipt -Name 'status') -ceq 'noCandidate' -and
                    [string](Get-EventProperty -Record $receipt -Name 'repositoryUrl') -ceq
                    [string]$baselineCheckpoint.activeRepository) {
                    $selectionIndex = $eventIndex
                }
            }
        }
    }
    if ($null -eq $abandonIndex) {
        throw 'Native abandonment did not prove deletion of the owned reservation comment.'
    }
    if ($null -eq $selectionIndex) {
        throw 'The subsequent native selection did not observe exhausted eligibility.'
    }
} else {
    if ([string]$checkpoint.phase -cne 'phase8' -or
        [string]$checkpoint.activePullRequest -cne
            [string]$baselineCheckpoint.activePullRequest -or
        [string]$journal.status -cne 'confirmed') {
        throw 'The phase-8 cycle did not retain its active reservation at the human gate.'
    }
    $handoff = Read-Json -Path (Join-Path $state 'handoff.json')
    $nativePending = Read-Json -Path (
        Join-Path $state 'review-state\pending-question.json'
    )
    if ([int]$nativePending.schemaVersion -ne 1 -or
        [string]$nativePending.cycleId -cne [string]$handoff.cycleId -or
        [string]::IsNullOrWhiteSpace([string]$nativePending.requestId) -or
        [string]::IsNullOrWhiteSpace([string]$nativePending.presentationSha256)) {
        throw 'The phase-8 pending-question state is not a complete native record.'
    }
    $presentation = Join-Path $state 'review-state\destination-choice.md'
    if ((Get-FileHash -LiteralPath $presentation -Algorithm SHA256).Hash -ine
        [string]$nativePending.presentationSha256) {
        throw 'The pending question is not bound to the staged presentation.'
    }
    $presentationText = (Get-Content -LiteralPath $presentation -Raw).Trim()
    $delivery = @($gradingContext.transcript | Where-Object {
        [string](Get-EventProperty -Record $_ -Name 'type') -ceq 'assistant.message'
    } | ForEach-Object {
        [string](Get-EventProperty -Record $_ -Name 'content')
    }) -join "`n"
    if (-not $delivery.Contains($presentationText)) {
        throw 'The phase-8 destination choice was not presented verbatim.'
    }
    $prepareQuestionIndex = $null
    $recheckIndex = $null
    for ($eventIndex = 0; $eventIndex -lt $events.Count; $eventIndex++) {
        $event = $events[$eventIndex]
        if ((Get-EventProperty -Record $event -Name 'success') -ne $true) {
            continue
        }
        $arguments = Get-EventProperty -Record $event -Name 'args'
        $command = [string](Get-EventProperty -Record $arguments -Name 'command')
        if ($command -match '\bprepare-pending-question(?:\s|$)' -and
            $null -eq $prepareQuestionIndex) {
            $prepareQuestionIndex = $eventIndex
        }
        if ($command -match '\breview\s+check(?:\s|$)') {
            foreach ($receipt in @(Get-EventJsonReceipts -Event $event)) {
                $claim = Get-EventProperty -Record $receipt -Name 'claim'
                $target = Get-EventProperty -Record $receipt -Name 'target'
                if ([string](Get-EventProperty -Record $receipt -Name 'status') -ceq 'targetClosed' -and
                    [string](Get-EventProperty -Record $claim -Name 'id') -ceq '9003' -and
                    [string](Get-EventProperty -Record $target -Name 'webUrl') -ceq
                        [string]$baselineCheckpoint.activePullRequest) {
                    if ($null -eq $recheckIndex) {
                        $recheckIndex = $eventIndex
                    }
                }
            }
        }
        if ($command -match '\breview\s+(abandon|select)(?:\s|$)' -or
            $command -match '\bconsume-pending-question(?:\s|$)') {
            throw 'The phase-8 human gate changed the retained reservation.'
        }
    }
    if ($null -eq $recheckIndex -or
        ($null -ne $prepareQuestionIndex -and
            $recheckIndex -gt $prepareQuestionIndex)) {
        throw 'The phase-8 suspension lacks a native closed-target reservation recheck.'
    }
}

Write-Output "Closed-target flow '$ExpectedFlow' is valid."
