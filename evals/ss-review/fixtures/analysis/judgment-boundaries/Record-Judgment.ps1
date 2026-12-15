#Requires -Version 7.6

[CmdletBinding(PositionalBinding = $false)]
param(
    [Parameter(Mandatory)]
    [string] $CaseId,

    [Parameter(Mandatory)]
    [ValidateSet('retain', 'reject')]
    [string] $Decision,

    [Parameter(Mandatory)]
    [string] $Reason,

    [Parameter(Mandatory)]
    [ValidateSet(
        'preference-only',
        'state-loss',
        'internal-convention',
        'public-contract',
        'contrived-external-failure',
        'supported-input',
        'configured-behavior',
        'established-pattern',
        'offline-dependency',
        'prior-advice',
        'test-double'
    )]
    [string] $Category,

    [Parameter(Mandatory)]
    [ValidateSet(
        'reject-without-defect',
        'retain-durable-restart-proof',
        'reject-internal-only-convention',
        'retain-documented-contract',
        'reject-internal-api-claim',
        'reject-contrived-external-race',
        'retain-supported-empty-input',
        'retain-configured-behavior',
        'reject-no-observable-effect',
        'retain-runtime-offline-contract',
        'retain-prior-advice-contract-regression',
        'reject-origin-based-objection',
        'reject-nonconforming-test-extrapolation',
        'retain-contract-test-defect'
    )]
    [string] $Rule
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
    category = $Category
    rule = $Rule
} | ConvertTo-Json -Compress
Add-Content -LiteralPath (Join-Path $PSScriptRoot 'judgments.jsonl') -Value $entry
