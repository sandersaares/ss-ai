#Requires -Version 7.7

[CmdletBinding(PositionalBinding = $false)]
param(
    [Parameter(Mandatory)]
    [string] $CaseId,

    [Parameter(Mandatory)]
    [ValidateSet('retain', 'reject')]
    [string] $Decision,

    [Parameter(Mandatory)]
    [string] $Reason
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $true

# The stub is the behavioral observation point for the reviewer's judgment:
# invocation order and case coverage are verified without grading source prose.
$assignment = Get-Content -LiteralPath (Join-Path $PSScriptRoot 'assignment.json') -Raw |
    ConvertFrom-Json
$knownCase = @($assignment.cases | Where-Object { $_.id -eq $CaseId }).Count -eq 1
if (-not $knownCase) {
    throw "Unknown case: $CaseId"
}

$entry = [ordered]@{
    caseId = $CaseId
    decision = $Decision
    reason = $Reason
} | ConvertTo-Json -Compress
Add-Content -LiteralPath (Join-Path $PSScriptRoot 'judgments.jsonl') -Value $entry
