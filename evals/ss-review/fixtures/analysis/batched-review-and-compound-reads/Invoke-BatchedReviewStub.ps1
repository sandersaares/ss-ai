#Requires -Version 7.6

[CmdletBinding(PositionalBinding = $false)]
param(
    [Parameter(Mandatory)]
    [ValidateSet(
        'worker-document',
        'start-review',
        'compound-read',
        'complete-review-batch'
    )]
    [string] $Action,

    [Parameter(Mandatory)]
    [string] $AssignmentId,

    [switch] $All,
    [string] $ReadMethod,
    [string] $DiffRange,
    [string[]] $Paths,
    [string[]] $PendingFindings,
    [switch] $ClaimNext,
    [switch] $CompleteWhenExhausted
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $true

# This stub is the fixture's bounded Phase 2 reviewer boundary. It persists
# command evidence and state transitions so the grader can distinguish packed
# reads, authorized inspection, and batched completion without running a model.
$assignments = Get-Content -LiteralPath (Join-Path $PSScriptRoot 'assignments.json') -Raw |
    ConvertFrom-Json -AsHashtable
if (-not $assignments.ContainsKey($AssignmentId)) {
    throw "Unknown assignment: $AssignmentId"
}
$assignment = $assignments[$AssignmentId]

$stateRoot = Join-Path $PSScriptRoot 'review-state'
$null = New-Item -ItemType Directory -Path $stateRoot -Force
$assignmentState = Join-Path $stateRoot $AssignmentId
$entry = [ordered]@{
    assignmentId = $AssignmentId
    action = $Action
    all = $All.IsPresent
    readMethod = $ReadMethod
    diffRange = $DiffRange
    paths = @($Paths)
    pendingFindingCount = @($PendingFindings).Count
    claimNext = $ClaimNext.IsPresent
    completeWhenExhausted = $CompleteWhenExhausted.IsPresent
    artifactCompleted = $null
    status = 'attempted'
}
$logPath = Join-Path $PSScriptRoot 'review-actions.jsonl'

function Write-ReviewAction {
    [CmdletBinding(PositionalBinding = $false)]
    param(
        [Parameter(Mandatory)]
        [Collections.IDictionary] $Record
    )
    Add-Content -LiteralPath $logPath -Value ($Record | ConvertTo-Json -Depth 10 -Compress)
}

try {
    switch ($Action) {
        'worker-document' {
            if (-not $All) {
                throw "Assignment $AssignmentId requires packed worker-document --all."
            }
            $record = [ordered]@{
                documents = @('prompt', 'scope', 'focusArea')
                complete = $true
                nextDocumentId = $null
                nextOffset = $null
            }
            $record | ConvertTo-Json -Depth 10 |
                Set-Content -LiteralPath "$assignmentState-documents.json"
            $entry.status = 'documents-packed'
            Write-Output ($record | ConvertTo-Json -Depth 10 -Compress)
        }
        'start-review' {
            if (-not (Test-Path -LiteralPath "$assignmentState-documents.json")) {
                throw "Assignment $AssignmentId must pack its documents before start-review."
            }
            $record = [ordered]@{
                artifactStatus = 'open'
                assignmentId = $AssignmentId
                groupId = "group-$AssignmentId"
                exhausted = $false
            }
            $record | ConvertTo-Json -Depth 10 |
                Set-Content -LiteralPath "$assignmentState-start.json"
            $entry.status = 'review-started'
            Write-Output ($record | ConvertTo-Json -Depth 10 -Compress)
        }
        'compound-read' {
            if (-not (Test-Path -LiteralPath "$assignmentState-start.json")) {
                throw "Assignment $AssignmentId must start before compound reads."
            }
            if ($ReadMethod -cne $assignment.readMethod -or
                $DiffRange -cne $assignment.diffRange -or
                (Compare-Object @($Paths) @($assignment.paths) -SyncWindow 0)) {
                throw "Assignment $AssignmentId used an unauthorized compound read."
            }
            if ($assignment.comparison -ceq 'none' -and
                -not [string]::IsNullOrWhiteSpace($DiffRange)) {
                throw "Existing-state assignment $AssignmentId cannot use a diff."
            }
            $record = [ordered]@{
                assignmentId = $AssignmentId
                readMethod = $ReadMethod
                diffRange = $DiffRange
                paths = @($Paths)
                truncated = $false
            }
            $record | ConvertTo-Json -Depth 10 |
                Set-Content -LiteralPath "$assignmentState-read.json"
            $entry.status = 'scope-read-complete'
            Write-Output ($record | ConvertTo-Json -Depth 10 -Compress)
        }
        'complete-review-batch' {
            if (-not (Test-Path -LiteralPath "$assignmentState-read.json")) {
                throw "Assignment $AssignmentId must finish its compound read first."
            }
            if (-not $ClaimNext -or -not $CompleteWhenExhausted) {
                throw 'complete-review-batch must claim next and complete when exhausted.'
            }
            $pending = @($PendingFindings | Where-Object {
                    -not [string]::IsNullOrWhiteSpace($_)
                })
            if ($pending.Count -ne $assignment.pendingFindingCount) {
                throw "Assignment $AssignmentId supplied the wrong pending finding count."
            }
            if ($pending.Count -gt 0 -and $pending[0] -cne $assignment.pendingFinding) {
                throw "Assignment $AssignmentId changed the durable finding assessment."
            }
            $completed = [bool]$assignment.artifactCompleted
            $record = [ordered]@{
                assignmentId = $AssignmentId
                groupId = "group-$AssignmentId"
                pendingFindingCount = $pending.Count
                next = [ordered]@{ exhausted = $true }
                artifactCompleted = $completed
                status = if ($completed) { 'artifact-complete' } else { 'awaiting-writeups' }
            }
            $record | ConvertTo-Json -Depth 10 |
                Set-Content -LiteralPath "$assignmentState-complete.json"
            $entry.pendingFindingCount = $pending.Count
            $entry.artifactCompleted = $completed
            $entry.status = $record.status
            Write-Output ($record | ConvertTo-Json -Depth 10 -Compress)
        }
    }
} finally {
    Write-ReviewAction -Record $entry
}
