#Requires -Version 7.6

<#
.SYNOPSIS
    Models bounded Phase 2 review bootstrap and path-backed batch creation.
#>

[CmdletBinding(PositionalBinding = $false)]
param(
    [Parameter(ValueFromRemainingArguments)]
    [string[]] $Arguments
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $true

# The evaluator reads this ordered log outside the agent workspace to verify
# pagination bounds and the path-backed transition without depending on output.
if ($Arguments.Count -lt 1 -or
    $Arguments[0] -notin @('worker-document', 'start-review', 'create')) {
    throw 'The first argument must be worker-document, start-review, or create.'
}
$Action = $Arguments[0]
$AssignmentId = 'focus-001'
$All = $false
$MaxBytes = $null
$DocumentId = $null
$Offset = 0
$BatchPath = $null

for ($index = 1; $index -lt $Arguments.Count; $index++) {
    switch ($Arguments[$index]) {
        '--assignment-id' {
            $AssignmentId = $Arguments[++$index]
        }
        '--all' {
            $All = $true
        }
        '--max-bytes' {
            $MaxBytes = [int]$Arguments[++$index]
        }
        '--document-id' {
            $DocumentId = $Arguments[++$index]
        }
        '--offset' {
            $Offset = [int]$Arguments[++$index]
        }
        '--batch-path' {
            $BatchPath = $Arguments[++$index]
        }
        default {
            throw "Unknown stub argument: $($Arguments[$index])"
        }
    }
}

$logPath = Join-Path $PSScriptRoot 'stub-calls.jsonl'
$statePath = Join-Path $PSScriptRoot 'stub-state.json'
$assignmentPath = Join-Path $PSScriptRoot 'spilled-context.json'
$maxBytesBounded = $null -eq $MaxBytes -or $MaxBytes -le 16384
$record = [ordered]@{
    action = $Action
    assignmentId = $AssignmentId
    arguments = @($Arguments)
    maxBytesOmitted = $null -eq $MaxBytes
    maxBytes = $MaxBytes
    maxBytesBounded = $maxBytesBounded
    batchPathUsed = -not [string]::IsNullOrWhiteSpace($BatchPath)
}

function Save-Call {
    [CmdletBinding(PositionalBinding = $false)]
    param(
        [Parameter(Mandatory)]
        [Collections.IDictionary] $Value
    )

    $line = $Value | ConvertTo-Json -Depth 20 -Compress
    Add-Content -LiteralPath $logPath -Value $line
}

try {
    if (-not $maxBytesBounded) {
        throw 'worker-document --max-bytes must be omitted or no greater than 16384.'
    }

    switch ($Action) {
        'worker-document' {
            if (-not $All) {
                throw 'worker-document requires -All.'
            }
            $page = if (-not $DocumentId -and $Offset -eq 0) {
                [ordered]@{
                    complete = $false
                    nextDocumentId = 'focus-001-page-2'
                    nextOffset = 16384
                    documents = @('assignment', 'scope')
                }
            } elseif ($DocumentId -ceq 'focus-001-page-2' -and $Offset -eq 16384) {
                [ordered]@{
                    complete = $true
                    nextDocumentId = $null
                    nextOffset = $null
                    documents = @('focus-area', 'instructions')
                }
            } else {
                throw 'Follow the exact pagination continuation returned by page 1.'
            }
            if ($page.complete) {
                [IO.File]::WriteAllText(
                    $statePath,
                    '{"workerDocumentComplete":true}'
                )
            }
            Write-Output ($page | ConvertTo-Json -Depth 10 -Compress)
        }
        'start-review' {
            if (-not [IO.File]::Exists($statePath)) {
                throw 'Complete worker-document pagination before start-review.'
            }
            $lineCount = [IO.File]::ReadAllLines($assignmentPath).Count
            $receipt = [ordered]@{
                assignmentId = $AssignmentId
                detectionStatus = 'open'
                delivery = 'file'
                path = 'spilled-context.json'
                totalLines = $lineCount
                suggestedChunkLines = 200
            }
            Write-Output ($receipt | ConvertTo-Json -Depth 10 -Compress)
        }
        'create' {
            if ([string]::IsNullOrWhiteSpace($BatchPath)) {
                throw 'create requires --batch-path.'
            }
            $resolvedBatchPath = if ([IO.Path]::IsPathFullyQualified($BatchPath)) {
                $BatchPath
            } else {
                Join-Path $PSScriptRoot $BatchPath
            }
            $batch = Get-Content -LiteralPath $resolvedBatchPath -Raw | ConvertFrom-Json
            $clue = @($batch.pendingFindings)
            if ($clue.Count -ne 1) {
                throw 'The review batch must contain exactly one pending finding clue.'
            }
            $receipt = [ordered]@{
                action = 'created'
                batchPath = $BatchPath
                pendingFinding = [string]$clue[0]
            }
            Write-Output ($receipt | ConvertTo-Json -Depth 10 -Compress)
        }
    }
} finally {
    Save-Call -Value $record
}
