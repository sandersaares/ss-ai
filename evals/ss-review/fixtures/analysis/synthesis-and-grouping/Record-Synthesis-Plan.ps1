#Requires -Version 7.7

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
    [string] $FindingDisposition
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
            [string]::IsNullOrWhiteSpace($FindingDisposition)) {
            throw 'Synthesis actions require thesis, remedy, and source disposition.'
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
} | ConvertTo-Json -Compress
Add-Content -LiteralPath (Join-Path $PSScriptRoot 'plan-actions.jsonl') -Value $entry
