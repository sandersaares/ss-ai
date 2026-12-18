#Requires -Version 7.6

[CmdletBinding(PositionalBinding = $false)]
param(
    [Parameter(Mandatory)]
    [ValidateSet('core', 'focus-area')]
    [string] $Role,

    [Parameter(Mandatory)]
    [ValidateSet('snapshot', 'changes', 'discussion', 'self-requests')]
    [string] $Section,

    [ValidateSet('full', 'external-bot-only', 'unrequested-regression', 'excess-scope')]
    [string] $Case = 'full'
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $true

$evidence = Get-Content -LiteralPath (Join-Path $PSScriptRoot 'evidence.json') -Raw |
    ConvertFrom-Json
switch ($Case) {
    'external-bot-only' {
        $evidence.changes = @($evidence.changes | Where-Object id -eq 'c1')
        $evidence.'self-requests'.requests = @()
        $evidence.snapshot.selfRequestCount = 0
    }
    'unrequested-regression' {
        $evidence.changes = @($evidence.changes | Where-Object id -in @('c1', 'c4'))
        $evidence.'self-requests'.requests = @(
            $evidence.'self-requests'.requests |
                Where-Object providerCommentId -eq 'github:issue-comment:6'
        )
        $evidence.snapshot.selfRequestCount = 1
    }
    'excess-scope' {
        $change = @($evidence.changes | Where-Object id -eq 'c1')[0]
        $change.effect = 'Adds the requested public behavior and an unrelated API operation.'
        $evidence.changes = @($change)
        $evidence.'self-requests'.requests = @(
            $evidence.'self-requests'.requests |
                Where-Object providerCommentId -eq 'github:issue-comment:6'
        )
        $evidence.snapshot.selfRequestCount = 1
    }
}
if ($Section -eq 'self-requests' -and $Role -ne 'core') {
    throw 'This scenario binds self-request delivery to the core worker.'
}

$property = $evidence.PSObject.Properties[$Section]
if ($null -eq $property) {
    throw "Missing fixture section '$Section'."
}

$logPath = Join-Path $PSScriptRoot 'invocations.jsonl'
$count = if (Test-Path -LiteralPath $logPath) {
    @(Get-Content -LiteralPath $logPath).Count
} else {
    0
}
[ordered]@{
    operation = 'read'
    role = $Role
    section = $Section
    sequence = $count + 1
    success = $true
} | ConvertTo-Json -Compress | Add-Content -LiteralPath $logPath

[ordered]@{
    role = $Role
    section = $Section
    evidence = $property.Value
} | ConvertTo-Json -Depth 20
