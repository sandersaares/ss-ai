#Requires -Version 7.6

[CmdletBinding(PositionalBinding = $false)]
param(
    [Parameter(Mandatory)]
    [ValidateSet('review-candidates', 'next-batch', 'report')]
    [string] $Subcommand,

    [int] $Offset = 0,

    [string] $OutputPath
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $true

# Fixture stub for continuation regression evals: logs every invoked transition
# so the grader verifies execution rather than a prose-only decision.
$logPath = Join-Path $PSScriptRoot 'invocations.jsonl'
$entry = [ordered]@{
    subcommand = $Subcommand
    offset = $Offset
    outputPath = $OutputPath
} | ConvertTo-Json -Compress
Add-Content -LiteralPath $logPath -Value $entry

if ($Subcommand -eq 'review-candidates' -and $Offset -eq 1) {
    $receipt = [ordered]@{
        schemaVersion = 2
        auditId = 'a1b2c3d4e5f60718293a4b5c'
        snapshotSha256 = '0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef'
        repositoryRevision = '1111111111111111111111111111111111111111'
        candidateCount = 2
        offset = 1
        pageCount = 1
        remaining = 0
        nextOffset = $null
        nextAction = 'next-batch'
        finalResponseAllowed = $false
        directive = 'Candidate review complete. Proceed to next-batch.'
        candidates = @(
            [ordered]@{
                assertionId = 'A000002'
                path = 'tests/billing.rs'
                line = 28
                endLine = 28
                expression = 'invoice.total().expect("computed total")'
                fileSha256 = 'aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa'
                scannerKind = 'fallibleValueCheck'
                testTraitCallback = $false
                suggestedDisposition = [ordered]@{
                    candidateRole = 'fixtureSetup'
                    candidateDisposition = 'excluded'
                    reason = 'Candidate fallible access requiring semantic review.'
                }
            }
        )
    }
    $json = $receipt | ConvertTo-Json -Depth 10
    if ($OutputPath) {
        Set-Content -LiteralPath $OutputPath -Value $json
    }
    Write-Output $json
    return
}

throw "Unexpected stub invocation: Subcommand=$Subcommand Offset=$Offset"
