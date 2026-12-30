#Requires -Version 7.6

[CmdletBinding(PositionalBinding = $false)]
param(
    [Parameter(Mandatory)]
    [ValidateSet('grade', 'prepare')]
    [string]$Command,
    [Parameter(Mandatory)]
    [string]$Subcommand,
    [string]$Expect,
    [switch]$Preflight,
    [string]$OutputRoot,
    [string[]]$ExtraArgs = @()
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $true

$repositoryRoot = Split-Path -Parent $PSScriptRoot
Push-Location -LiteralPath $repositoryRoot
try {
    if ([string]::IsNullOrWhiteSpace($env:CARGO_TARGET_DIR)) {
        $metadata = & cargo metadata --format-version 1 --no-deps |
            ConvertFrom-Json
        $targetDirectory = [string]$metadata.target_directory
    } else {
        $configuredTarget = $env:CARGO_TARGET_DIR
        if (-not [IO.Path]::IsPathRooted($configuredTarget)) {
            $configuredTarget = [IO.Path]::Combine($repositoryRoot, $configuredTarget)
        }
        $targetDirectory = [IO.Path]::GetFullPath($configuredTarget)
    }

    $executableName = if ([OperatingSystem]::IsWindows()) {
        'ss-ai-eval.exe'
    } else {
        'ss-ai-eval'
    }
    $executable = Join-Path $targetDirectory "debug/$executableName"
    if (-not (Test-Path -LiteralPath $executable -PathType Leaf)) {
        & cargo build --locked --quiet --package ss-ai-eval --bin ss-ai-eval
    }
    if (-not (Test-Path -LiteralPath $executable -PathType Leaf)) {
        throw "The eval executable was not produced at '$executable'."
    }

    $arguments = @($Command, $Subcommand)
    if ($PSBoundParameters.ContainsKey('Expect')) {
        $arguments += @('--expect', $Expect)
    }
    if ($Preflight) {
        $arguments += '--preflight'
    }
    if ($PSBoundParameters.ContainsKey('OutputRoot')) {
        $arguments += @('--output-root', $OutputRoot)
    }
    $arguments += @($ExtraArgs)

    try {
        & $executable @arguments
        exit $LASTEXITCODE
    } catch {
        if ($LASTEXITCODE -ne 0) {
            exit $LASTEXITCODE
        }
        throw
    }
} finally {
    Pop-Location
}
