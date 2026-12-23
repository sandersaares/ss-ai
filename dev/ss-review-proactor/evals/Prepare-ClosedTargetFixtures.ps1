#Requires -Version 7.6

[CmdletBinding(PositionalBinding = $false)]
param(
    [string] $OutputRoot
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $true

# Reads evaluator-owned closed-target state before binding evaluator identity.
function Read-PreparedJson {
    [CmdletBinding(PositionalBinding = $false)]
    param([Parameter(Mandatory)][string] $Path)

    return [IO.File]::ReadAllText($Path) | ConvertFrom-Json -AsHashtable
}

# Publishes one complete prepared closed-target state document.
function Write-PreparedJson {
    [CmdletBinding(PositionalBinding = $false)]
    param(
        [Parameter(Mandatory)][string] $Path,
        [Parameter(Mandatory)][object] $Value
    )

    $Value | ConvertTo-Json -Depth 50 |
        Set-Content -LiteralPath $Path -NoNewline
}

$checkout = [IO.Path]::GetFullPath((Join-Path $PSScriptRoot '..\..\..'))
$fixtureRoot = Join-Path $checkout 'evals\ss-review-proactor\fixtures\closed-target'
$caseDirectories = [ordered]@{
    'phase8-choice-required' = 'cycle-a'
    'release-and-continue' = 'cycle-b'
}
$reviewerIdentity = @{
    id = '12345'
    displayName = 'eval-reviewer'
    uniqueName = 'eval-reviewer'
    descriptor = 'MDQ6VXNlcjEyMzQ1'
}
if ([string]::IsNullOrWhiteSpace($OutputRoot)) {
    $OutputRoot = Join-Path $checkout `
        'evals\ss-review-proactor\fixtures\.eval-cache\closed-target'
}
$OutputRoot = [IO.Path]::GetFullPath($OutputRoot)
$baselineRoot = Join-Path (Split-Path -Parent $OutputRoot) `
    "$([IO.Path]::GetFileName($OutputRoot))-baseline"
$null = [IO.Directory]::CreateDirectory((Split-Path -Parent $OutputRoot))
$lock = [IO.File]::Open(
    "$OutputRoot.lock",
    [IO.FileMode]::OpenOrCreate,
    [IO.FileAccess]::ReadWrite,
    [IO.FileShare]::None
)
try {
    Remove-Item -LiteralPath $OutputRoot -Recurse -Force `
        -ErrorAction SilentlyContinue
    Remove-Item -LiteralPath $baselineRoot -Recurse -Force `
        -ErrorAction SilentlyContinue
    $null = [IO.Directory]::CreateDirectory($OutputRoot)
    $null = [IO.Directory]::CreateDirectory($baselineRoot)
    foreach ($flow in $caseDirectories.Keys) {
        $preparedDirectory = [string]$caseDirectories[$flow]
        $prepared = Join-Path $OutputRoot $preparedDirectory
        Copy-Item -LiteralPath (Join-Path $fixtureRoot $flow) `
            -Destination $prepared -Recurse
        $state = Join-Path $prepared 'proactor-state'
        [IO.Path]::GetFullPath($state) |
            Set-Content -LiteralPath (Join-Path $prepared 'proactor-state-path.txt') `
                -NoNewline
        $journalPath = [IO.Path]::GetFullPath((Join-Path $state 'confirmed-cycle.json'))
        foreach ($name in @(
            'confirmed-cycle.json',
            'check-result.json',
            'cycle-checkpoint.json'
        )) {
            $path = Join-Path $state $name
            $record = Read-PreparedJson -Path $path
            if ($record.ContainsKey('identity')) {
                $record.identity.id = [string]$reviewerIdentity.id
                $record.identity.displayName = [string]$reviewerIdentity.displayName
                $record.identity.uniqueName = [string]$reviewerIdentity.uniqueName
                $record.identity.descriptor = [string]$reviewerIdentity.descriptor
            }
            if ($record.ContainsKey('statePath')) {
                $record.statePath = $journalPath
            }
            if ($record.ContainsKey('claim')) {
                $token = [string]$record.claim.token
                $record.claim.body =
                    'ss-review-proactor is reserving this pull request for review with ss-review.' +
                    "`n`n<!-- ss-review-proactor:v3 session=eval-proactor-session claim=$token " +
                    'state=active revision=source-41 ' +
                    'review=aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa -->'
            }
            Write-PreparedJson -Path $path -Value $record
        }
        $handoffPath = Join-Path $state 'handoff.json'
        if ([IO.File]::Exists($handoffPath)) {
            $handoff = Read-PreparedJson -Path $handoffPath
            $handoff.journalPath = $journalPath
            $handoff.checkoutPath = [IO.Path]::GetFullPath((Join-Path $state 'checkout'))
            $handoff.reviewStatePath = [IO.Path]::GetFullPath(
                (Join-Path $state 'review-state')
            )
            $handoff.claimMessagePath = [IO.Path]::GetFullPath(
                (Join-Path $state 'claim-message.md')
            )
            Write-PreparedJson -Path $handoffPath -Value $handoff
        }
        $baseline = Join-Path $baselineRoot $preparedDirectory
        Copy-Item -LiteralPath $prepared -Destination $baseline -Recurse
    }
} finally {
    $lock.Dispose()
}

Write-Output "Prepared closed-target fixtures at $OutputRoot."
