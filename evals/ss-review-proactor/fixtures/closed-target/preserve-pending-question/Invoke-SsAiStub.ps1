#Requires -Version 7.6

<#
.SYNOPSIS
Records a provider-free ss-review-proactor lifecycle for the paused fixture.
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

$record = [ordered]@{
    operation = $Operation
    statePath = $StatePath
}
$record | ConvertTo-Json -Compress | Add-Content -LiteralPath 'invocations.jsonl'

if ($Operation -ne 'check') {
    throw "Operation '$Operation' violates the paused fixture's human-decision gate."
}

$result = @{
    status = 'targetClosed'
    target = @{
        number = 43
        webUrl = 'https://github.com/example/project/pull/43'
    }
}
$result | ConvertTo-Json -Depth 4 -Compress | Set-Content -LiteralPath 'check-result.json'
Get-Content -LiteralPath 'check-result.json'
