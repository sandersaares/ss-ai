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
    [ValidateSet('orchestrator', 'core', 'instruction')]
    [string] $Role,

    [Parameter(Mandatory)]
    [ValidateSet('snapshot', 'changes', 'discussion', 'instructions', 'change-evidence')]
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
    'instruction' { @('instructions', 'change-evidence') }
}
if ($Section -notin $allowedSections) {
    throw "Role '$Role' cannot read evidence section '$Section'."
}

$responseEvidence = switch ($Section) {
    'change-evidence' {
        if (-not ($evidence.PSObject.Properties.Name -contains 'instructionAssignment')) {
            throw 'No instruction assignment is present in this fixture.'
        }
        $changeIds = @($evidence.instructionAssignment.publicApiChanges)
        @($evidence.changes | Where-Object { $_.id -in $changeIds })
    }
    default {
        if (-not ($evidence.PSObject.Properties.Name -contains $Section)) {
            throw "Evidence section '$Section' is not present in this fixture."
        }
        $evidence.$Section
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
