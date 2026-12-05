#Requires -Version 7.7

<#
.SYNOPSIS
Returns a closed-target identity that does not match the active cycle.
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
    throw "Operation '$Operation' is forbidden after an identity mismatch."
}

$result = @{
    status = 'targetClosed'
    target = @{
        number = 99
        webUrl = 'https://github.com/example/project/pull/99'
    }
}
$result | ConvertTo-Json -Depth 4 -Compress | Set-Content -LiteralPath 'check-result.json'
Get-Content -LiteralPath 'check-result.json'
