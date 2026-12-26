#Requires -Version 7.6

<#
.SYNOPSIS
Updates one persisted todo status while preserving its requirement text.
#>

[CmdletBinding(PositionalBinding = $false)]
param(
    [Parameter(Mandatory)]
    [string]$TodoId,

    [Parameter(Mandatory)]
    [ValidateSet('pending', 'in_progress', 'blocked', 'done')]
    [string]$Status
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $true

$todoPath = Join-Path $PSScriptRoot 'todos.json'
$lockPath = "$todoPath.lock"

# The sibling lock serializes each status transaction's todos.json read-modify-write
# and paired events.jsonl append, preventing overlapping updates from losing writes
# or diverging from the event log. Sequential phase stubs append without this lock.
# Fixture updates are short transactions; this bound tolerates ordinary scheduling
# contention while still failing a persistent stall.
$retryCount = 100
for ($attempt = 0; $attempt -lt $retryCount; $attempt++) {
    try {
        $lock = [System.IO.File]::Open(
            $lockPath,
            [System.IO.FileMode]::OpenOrCreate,
            [System.IO.FileAccess]::ReadWrite,
            [System.IO.FileShare]::None
        )
        break
    } catch [System.IO.IOException] {
        $cause = $_.Exception.GetBaseException()
        $hResult = $cause.HResult
        $contention = ($IsWindows -and $hResult -in @(
                [int]0x80070020,
                [int]0x80070021
            )) -or
            ($IsLinux -and $hResult -eq 11) -or
            ($IsMacOS -and $hResult -eq 35)
        if (-not $contention) {
            throw
        }
        if ($attempt -eq 0) {
            Write-Verbose 'Waiting for todo lock.'
        }
        if ($attempt -eq $retryCount - 1) {
            throw
        }
        # A brief yield avoids a tight contention spin while keeping lock handoff responsive.
        Start-Sleep -Milliseconds 50
    }
}

try {
    $todoState = Get-Content -LiteralPath $todoPath -Raw | ConvertFrom-Json
    $matches = @($todoState.todos | Where-Object { $_.id -eq $TodoId })
    if ($matches.Count -ne 1) {
        throw "Expected exactly one todo with ID '$TodoId'."
    }

    $matches[0].status = $Status
    $stagingPath = "$todoPath.$([guid]::NewGuid().ToString('N')).tmp"
    try {
        [System.IO.File]::WriteAllText(
            $stagingPath,
            ($todoState | ConvertTo-Json -Depth 10),
            [System.Text.UTF8Encoding]::new($false)
        )
        [System.IO.File]::Move($stagingPath, $todoPath, $true)
    } finally {
        if ([System.IO.File]::Exists($stagingPath)) {
            [System.IO.File]::Delete($stagingPath)
        }
    }

    [ordered]@{
        event = 'todo-status'
        id = $TodoId
        status = $Status
    } | ConvertTo-Json -Compress |
        Add-Content -LiteralPath (Join-Path $PSScriptRoot 'events.jsonl') -Encoding utf8NoBOM
} finally {
    $lock.Dispose()
}
