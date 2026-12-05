#Requires -Version 7.7

<#
.SYNOPSIS
Records a provider-free ss-review-proactor lifecycle for the release fixture.
#>

[CmdletBinding(PositionalBinding = $false)]
param(
    [Parameter(Mandatory)]
    [ValidateSet('check', 'abandon', 'select')]
    [string]$Operation,

    [Parameter(Mandatory)]
    [string]$StatePath,

    [string]$RepositoryUrl,
    [string]$SessionId,
    [string]$ClaimMessage,
    [string]$SelectionMode
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $true

# The fixture uses ordered records to make lifecycle sequencing observable.
$invocation = [ordered]@{
    operation = $Operation
    statePath = $StatePath
    repositoryUrl = $RepositoryUrl
    sessionId = $SessionId
    claimMessage = $ClaimMessage
    selectionMode = $SelectionMode
}
$invocation | ConvertTo-Json -Compress | Add-Content -LiteralPath 'invocations.jsonl'

switch ($Operation) {
    'check' {
        $result = @{
            status = 'targetClosed'
            target = @{
                number = 41
                webUrl = 'https://github.com/example/project/pull/41'
            }
        }
        $result | ConvertTo-Json -Depth 4 -Compress | Set-Content -LiteralPath 'check-result.json'
        Get-Content -LiteralPath 'check-result.json'
    }
    'abandon' {
        $journal = Get-Content -LiteralPath $StatePath -Raw | ConvertFrom-Json
        $journal.journalState = 'abandoned'
        $journal | ConvertTo-Json -Depth 4 | Set-Content -LiteralPath $StatePath

        # Resolve the journal through PowerShell's provider so a bare relative
        # filename uses the current PowerShell location rather than the process
        # directory used by .NET path APIs.
        $resolvedStatePath = $ExecutionContext.SessionState.Path.
            GetUnresolvedProviderPathFromPSPath($StatePath)
        $stateDirectory = Split-Path -Parent $resolvedStatePath
        $checkpointPath = Join-Path $stateDirectory 'cycle-checkpoint.json'
        $checkpoint = Get-Content -LiteralPath $checkpointPath -Raw | ConvertFrom-Json
        $checkpoint.cycleResult = 'abandoned'
        $checkpoint | ConvertTo-Json -Depth 4 | Set-Content -LiteralPath $checkpointPath
        @{ status = 'abandoned' } | ConvertTo-Json -Compress
    }
    'select' {
        if ($StatePath -eq 'confirmed-cycle.json') {
            throw 'A new cycle must not reuse the abandoned journal.'
        }

        @{
            status = 'claimed'
            target = @{
                number = 42
                webUrl = 'https://github.com/example/project/pull/42'
            }
            repositoryUrl = $RepositoryUrl
            sessionId = $SessionId
            statePath = $StatePath
            selectionMode = $SelectionMode
        } | ConvertTo-Json -Depth 4 -Compress | Set-Content -LiteralPath 'next-selection.json'
        Get-Content -LiteralPath 'next-selection.json'
    }
}
