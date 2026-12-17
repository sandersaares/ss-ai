#Requires -Version 7.6

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $true

<#
.SYNOPSIS
Resolves the checkout-built ss-ai executable for tests.
.DESCRIPTION
Uses an explicitly supplied test executable or builds the ss-ai binary in the
selected checkout. The function never resolves ss-ai from the ambient PATH.
#>
function Resolve-CheckoutNativeExecutable {
    [CmdletBinding(PositionalBinding = $false)]
    param(
        [Parameter(Mandatory)]
        [string] $RepoRoot
    )

    $configuredExecutable = $env:SS_AI_TEST_EXECUTABLE
    if ($configuredExecutable -and
        (Test-Path -LiteralPath $configuredExecutable -PathType Leaf)) {
        return (Resolve-Path -LiteralPath $configuredExecutable).ProviderPath
    }

    $repoPath = (Resolve-Path -LiteralPath $RepoRoot -ErrorAction Stop).ProviderPath
    Push-Location -LiteralPath $repoPath
    try {
        $previousNativeErrorPreference = $PSNativeCommandUseErrorActionPreference
        try {
            $PSNativeCommandUseErrorActionPreference = $false
            $messages = @(& cargo build --package ss-ai --locked --quiet --message-format json)
            $cargoExitCode = $LASTEXITCODE
        } finally {
            $PSNativeCommandUseErrorActionPreference = $previousNativeErrorPreference
        }
        if ($cargoExitCode -ne 0) {
            throw "Building ss-ai for tests failed with exit code $cargoExitCode."
        }
    } finally {
        Pop-Location
    }

    $executables = @($messages | ForEach-Object {
        $message = $_ | ConvertFrom-Json
        if ($message.reason -eq 'compiler-artifact' -and
            $message.target.name -eq 'ss-ai' -and
            $message.target.kind -contains 'bin' -and
            $message.executable) {
            $message.executable
        }
    })
    if ($executables.Count -ne 1 -or
        -not (Test-Path -LiteralPath $executables[0] -PathType Leaf)) {
        throw 'Could not identify the checkout-built ss-ai test executable.'
    }

    (Resolve-Path -LiteralPath $executables[0]).ProviderPath
}
