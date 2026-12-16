#Requires -Version 7.6

[CmdletBinding(PositionalBinding = $false)]
param(
    [Parameter(Mandatory)]
    [string] $Fixture
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $true

. (Join-Path $PSScriptRoot 'lib\PreparationOrchestrationGrader.ps1')

try {
    Invoke-PreparationOrchestrationGrader -Fixture $Fixture `
        -Workspace $env:WAZA_WORKSPACE_DIR -ContextPath $env:WAZA_GRADING_CONTEXT
} catch {
    [Console]::Error.WriteLine($_.Exception.Message)
    exit 1
}