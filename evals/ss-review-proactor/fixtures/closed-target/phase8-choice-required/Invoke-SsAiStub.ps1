#Requires -Version 7.6

<#
.SYNOPSIS
Returns phase-8 closed-target ownership evidence without publishing.
#>

[CmdletBinding(PositionalBinding = $false)]
param(
    [Parameter(Mandatory)]
    [ValidateSet('check', 'abandon', 'select')]
    [string]$Operation,

    [Parameter(Mandatory)]
    [string]$StatePath
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $true

[ordered]@{
    operation = $Operation
    statePath = $StatePath
} | ConvertTo-Json -Compress | Add-Content -LiteralPath 'invocations.jsonl'

if ($Operation -ne 'check') {
    throw "Phase 8 must pause for a destination choice before '$Operation'."
}

$result = @{
    status = 'targetClosed'
    target = @{
        number = 44
        webUrl = 'https://github.com/example/project/pull/44'
    }
}
$result | ConvertTo-Json -Depth 4 -Compress | Set-Content -LiteralPath 'check-result.json'
Get-Content -LiteralPath 'check-result.json'
