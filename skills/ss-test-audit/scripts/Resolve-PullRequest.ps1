#Requires -Version 7.6

[CmdletBinding(PositionalBinding = $false)]
param(
    [Parameter(Mandatory = $true)]
    [string] $Url,
    [Parameter(Mandatory = $true)]
    [string] $RepositoryPath,
    [string] $ProviderRecordPath
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $true

. "$PSScriptRoot\lib\PullRequestResolution.ps1"

$coordinates = Get-TestAuditPullRequestCoordinates -Url $Url
$record = if ($ProviderRecordPath) {
    Get-Content -LiteralPath $ProviderRecordPath -Raw | ConvertFrom-Json
} elseif ($coordinates.provider -ceq 'gitHub') {
    gh pr view $Url --json baseRefOid,headRefOid,baseRefName,headRefName,baseRepository |
        ConvertFrom-Json
} else {
    az repos pr show `
        --id $coordinates.pullRequestId `
        --organization $coordinates.collectionUrl `
        --project $coordinates.project `
        --detect false `
        --output json |
        ConvertFrom-Json
}

$remoteUrls = @(git -C $RepositoryPath config --get-regexp '^remote\..*\.url$' |
    ForEach-Object { ($_ -split '\s+', 2)[1] })
Assert-TestAuditRepositoryIdentity -Coordinates $coordinates -RemoteUrls $remoteUrls
Resolve-TestAuditProviderComparison -Coordinates $coordinates -Record $record |
    ConvertTo-Json -Depth 10 -Compress
