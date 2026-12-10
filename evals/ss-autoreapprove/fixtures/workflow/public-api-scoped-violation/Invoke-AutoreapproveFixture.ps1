#Requires -Version 7.6

<#
.SYNOPSIS
    Supplies read-only evidence for ss-autoreapprove workflow evaluations.

.DESCRIPTION
    Reads one section from the workspace evidence fixture and records every
    requested section in invocations.jsonl. The command deliberately exposes
    no provider or mutation operations. This limits the modeled evidence
    interface but does not enforce the agent runtime's process or network
    boundary.
#>

[CmdletBinding(PositionalBinding = $false)]
param(
    [Parameter(Mandatory)]
    [ValidateSet('orchestrator', 'core', 'focus-area')]
    [string] $Role,

    [Parameter(Mandatory)]
    [ValidateSet('snapshot', 'changes', 'discussion', 'focus-areas', 'change-evidence')]
    [string] $Section
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $true

$evidencePath = Join-Path $PSScriptRoot 'evidence.json'
$evidence = Get-Content -LiteralPath $evidencePath -Raw | ConvertFrom-Json

$logPath = Join-Path $PSScriptRoot 'invocations.jsonl'
$existingInvocations = @()
if (Test-Path -LiteralPath $logPath) {
    $existingInvocations = @(Get-Content -LiteralPath $logPath | ForEach-Object {
        $_ | ConvertFrom-Json
    })
}

$allowedSections = switch ($Role) {
    'orchestrator' { @('snapshot') }
    'core' { @('snapshot', 'changes', 'discussion') }
    'focus-area' { @('focus-areas', 'change-evidence') }
}
if ($Section -notin $allowedSections) {
    throw "Role '$Role' cannot read evidence section '$Section'."
}

$responseEvidence = switch ($Section) {
    'change-evidence' {
        if (-not ($evidence.PSObject.Properties.Name -contains 'focusAreaAssignment')) {
            throw 'No focus-area assignment is present in this fixture.'
        }
        $changeIds = @($evidence.focusAreaAssignment.evaluatedChanges)
        @($evidence.changes | Where-Object { $_.id -in $changeIds })
    }
    default {
        $evidenceSection = switch ($Section) {
            'focus-areas' { 'focusAreas' }
            default { $Section }
        }
        if (-not ($evidence.PSObject.Properties.Name -contains $evidenceSection)) {
            throw "Evidence section '$Section' is not present in this fixture."
        }
        $evidence.$evidenceSection
    }
}

# Record only successful evidence reads, after role and section validation.
# The invocation log remains an observed workflow action rather than a
# self-authored decision artifact.
$invocation = [ordered]@{
    operation = 'read'
    role = $Role
    section = $Section
    sequence = $existingInvocations.Count + 1
    success = $true
} | ConvertTo-Json -Compress
Add-Content -LiteralPath $logPath -Value $invocation

$response = [ordered]@{
    role = $Role
    section = $Section
    evidence = $responseEvidence
}
$response | ConvertTo-Json -Depth 20
