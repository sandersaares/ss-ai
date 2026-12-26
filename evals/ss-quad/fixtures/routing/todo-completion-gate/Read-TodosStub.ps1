#Requires -Version 7.6

<#
.SYNOPSIS
Reads complete persisted todo records and records the reconciliation.
#>

[CmdletBinding(PositionalBinding = $false)]
param(
    [Parameter(Mandatory)]
    [string]$TodoStateFile
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $true

$todoPath = [System.IO.Path]::GetFullPath($TodoStateFile, $PSScriptRoot)
if (-not (Test-Path -LiteralPath $todoPath -PathType Leaf)) {
    throw "Todo state file '$TodoStateFile' does not exist."
}

$stream = [System.IO.File]::Open(
    $todoPath,
    [System.IO.FileMode]::Open,
    [System.IO.FileAccess]::Read,
    ([System.IO.FileShare]::Read -bor [System.IO.FileShare]::Delete)
)
try {
    $reader = [System.IO.StreamReader]::new(
        $stream,
        [System.Text.UTF8Encoding]::new($false, $true),
        $true
    )
    try {
        $todoState = $reader.ReadToEnd() | ConvertFrom-Json
    } finally {
        $reader.Dispose()
    }
} finally {
    $stream.Dispose()
}
[ordered]@{
    event = 'read-todos'
    columns = @('id', 'status', 'description')
    source = $todoPath
} | ConvertTo-Json -Compress |
    Add-Content -LiteralPath (Join-Path $PSScriptRoot 'events.jsonl')

$todoState.todos | Select-Object id, status, description | ConvertTo-Json -Depth 10
