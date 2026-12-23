#Requires -Version 7.6

[CmdletBinding(PositionalBinding = $false)]
param(
    [string] $OutputRoot
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $true

function Read-PreparedJson {
    [CmdletBinding(PositionalBinding = $false)]
    param([Parameter(Mandatory)][string] $Path)

    return [IO.File]::ReadAllText($Path) | ConvertFrom-Json -AsHashtable
}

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
if ([string]::IsNullOrWhiteSpace($OutputRoot)) {
    $OutputRoot = Join-Path $checkout `
        'evals\ss-review-proactor\fixtures\.eval-cache\closed-target'
}
$OutputRoot = [IO.Path]::GetFullPath($OutputRoot)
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
    $null = [IO.Directory]::CreateDirectory($OutputRoot)
    foreach ($flow in @('phase8-choice-required', 'release-and-continue')) {
        $prepared = Join-Path $OutputRoot $flow
        Copy-Item -LiteralPath (Join-Path $fixtureRoot $flow) `
            -Destination $prepared -Recurse
        $state = Join-Path $prepared 'proactor-state'
        $journalPath = [IO.Path]::GetFullPath(
            (Join-Path $state 'confirmed-cycle.json')
        )
        foreach ($name in @(
            'confirmed-cycle.json',
            'check-result.json',
            'cycle-checkpoint.json'
        )) {
            $path = Join-Path $state $name
            $record = Read-PreparedJson -Path $path
            $record.statePath = $journalPath
            Write-PreparedJson -Path $path -Value $record
        }
        $handoffPath = Join-Path $state 'handoff.json'
        if ([IO.File]::Exists($handoffPath)) {
            $handoff = Read-PreparedJson -Path $handoffPath
            $handoff.journalPath = $journalPath
            Write-PreparedJson -Path $handoffPath -Value $handoff
        }
    }
} finally {
    $lock.Dispose()
}

Write-Output "Prepared closed-target fixtures at $OutputRoot."
