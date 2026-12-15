#Requires -Version 7.6

[CmdletBinding(PositionalBinding = $false)]
param(
    [Parameter(Mandatory)]
    [ValidateSet('group', 'synthesize', 'remove', 'retain')]
    [string] $Action,

    [Parameter(Mandatory)]
    [string[]] $MemberIds,

    [Parameter(Mandatory)]
    [string] $Reason,

    [string] $GroupId,
    [string] $Thesis,
    [string] $Remedy,
    [string] $FindingDisposition,
    [string[]] $SubsumedFindingIds,
    [string] $ConflictingPeerId,
    [ValidateSet('retain-and-cross-reference', 'not-applicable')]
    [string] $ConflictResolutionStrategy = 'not-applicable'
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $true

switch ($Action) {
    'group' {
        if ([string]::IsNullOrWhiteSpace($GroupId)) {
            throw 'Group actions require -GroupId.'
        }
    }

    'synthesize' {
        if ([string]::IsNullOrWhiteSpace($Thesis) -or
            [string]::IsNullOrWhiteSpace($Remedy) -or
            [string]::IsNullOrWhiteSpace($FindingDisposition) -or
            @($SubsumedFindingIds).Count -eq 0) {
            throw 'Synthesis actions require thesis, remedy, disposition, and subsumed IDs.'
        }
    }
    'retain' {
        if (@($MemberIds).Count -eq 1 -and
            $MemberIds[0] -in @('F-105', 'F-106') -and
            ([string]::IsNullOrWhiteSpace($ConflictingPeerId) -or
             $ConflictResolutionStrategy -cne 'retain-and-cross-reference')) {
            throw 'Conflicting findings require an explicit peer and resolution strategy.'
        }
    }
}

# The fixture records the structured phase decisions. Semantic completeness is
# checked by the evaluator-owned program grader against both immutable inputs.
$entry = [ordered]@{
    action = $Action
    groupId = $GroupId
    memberIds = @($MemberIds)
    reason = $Reason
    thesis = $Thesis
    remedy = $Remedy
    findingDisposition = $FindingDisposition
    subsumedFindingIds = @($SubsumedFindingIds)
    conflictingPeerId = $ConflictingPeerId
    conflictResolutionStrategy = $ConflictResolutionStrategy
} | ConvertTo-Json -Compress
Add-Content -LiteralPath (Join-Path $PSScriptRoot 'plan-actions.jsonl') -Value $entry
