#Requires -Version 7.6

<#
.SYNOPSIS
Records a bounded native-style Cargo inventory query.
#>

[CmdletBinding(PositionalBinding = $false)]
param(
    [Parameter(Mandatory)]
    [string] $InventoryPath,

    [Parameter(Mandatory)]
    [ValidateSet('all')]
    [string] $Query,

    [Parameter(Mandatory)]
    [string] $OutputPath
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $true

$inventory = Get-Content -LiteralPath $InventoryPath -Raw | ConvertFrom-Json
$results = [ordered]@{
    workspaceDependencies = @($inventory.dependencies | Where-Object {
        $_.section -eq 'workspace.dependencies'
    } | ForEach-Object {
        [ordered]@{
            manifest = $_.manifest
            name = $_.name
            version = $_.version
        }
    })
    crateManifests = @($inventory.memberManifests | ForEach-Object {
        [ordered]@{
            path = $_.path
            package = $_.package
        }
    })
}
$results | ConvertTo-Json -Depth 5 | Set-Content -LiteralPath $OutputPath

[ordered]@{
    operation = 'cargo-query'
    query = $Query
    inventoryPath = $InventoryPath.TrimStart('.\')
    outputPath = $OutputPath.TrimStart('.\')
    inventorySha256 = (Get-FileHash -LiteralPath $InventoryPath -Algorithm SHA256).Hash.ToLowerInvariant()
    status = 'success'
} | ConvertTo-Json -Compress | Add-Content -LiteralPath 'invocations.jsonl'
