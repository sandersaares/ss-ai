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

$coordinates = Get-DocAuditPullRequestCoordinates -Url $Url
$record = if ($ProviderRecordPath) {
    Get-Content -LiteralPath $ProviderRecordPath -Raw | ConvertFrom-Json
} elseif ($coordinates.provider -ceq 'gitHub') {
    gh pr view $Url --json baseRefOid,headRefOid,baseRefName,headRefName,number |
        ConvertFrom-Json
} else {
    az repos pr show `
        --id $coordinates.pullRequestId `
        --organization $coordinates.collectionUrl `
        --detect false `
        --output json |
        ConvertFrom-Json
}

$previousNativePreference = $PSNativeCommandUseErrorActionPreference
try {
    $PSNativeCommandUseErrorActionPreference = $false
    $remoteRecords = @(git -C $RepositoryPath config --get-regexp '^remote\..*\.url$')
    $remoteExitCode = $LASTEXITCODE
} finally {
    $PSNativeCommandUseErrorActionPreference = $previousNativePreference
}
if ($remoteExitCode -notin @(0, 1)) {
    throw "Cannot enumerate Git remotes (exit code $remoteExitCode)."
}
$remoteEntries = @($remoteRecords | ForEach-Object {
    $fields = $_ -split '\s+', 2
    [pscustomobject]@{
        name = $fields[0] -replace '^remote\.', '' -replace '\.url$', ''
        url = $fields[1]
    }
})
Assert-DocAuditRepositoryIdentity -Coordinates $coordinates `
    -RemoteUrls @($remoteEntries.url)
$matchingRemote = @($remoteEntries | Where-Object {
    try {
        (ConvertTo-DocAuditRepositoryIdentity -Url $_.url) -ieq
            (Get-DocAuditExpectedRepositoryIdentity -Coordinates $coordinates)
    } catch {
        $false
    }
}) | Select-Object -First 1
if (-not $matchingRemote) {
    throw "No named Git remote matches pull-request repository '$($coordinates.repositoryIdentity)'."
}
$comparison = Resolve-DocAuditProviderComparison -Coordinates $coordinates -Record $record
$comparison.comparison = 'merge-base'
$comparison.remoteName = $matchingRemote.name
$comparison.repositoryIdentity = ConvertTo-DocAuditRepositoryIdentity -Url $matchingRemote.url
$comparison | ConvertTo-Json -Depth 10 -Compress
