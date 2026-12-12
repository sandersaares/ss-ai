#Requires -Version 7.6

<#
.SYNOPSIS
Resolves pull request endpoints for a repository-verified merge-base audit.

.DESCRIPTION
Looks up provider endpoints, verifies that the local repository has a matching
configured remote, and emits a credential-free comparison receipt. A captured
provider record replaces only the endpoint lookup; identity verification still
runs. This script does not fetch commits or calculate the merge base.
See ..\commands.md for the complete workflow.

.PARAMETER Url
GitHub or Azure DevOps pull request browser URL.

.PARAMETER RepositoryPath
Local repository whose configured remote must identify the URL repository.

.PARAMETER ProviderRecordPath
Optional saved provider response. Live resolution preflights provider tooling.
#>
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

function Assert-DocAuditProviderPrerequisite {
    [CmdletBinding(PositionalBinding = $false)]
    param(
        [Parameter(Mandatory)]
        [string] $Provider
    )

    if ($Provider -ceq 'gitHub') {
        if (-not (Get-Command gh -CommandType Application -ErrorAction SilentlyContinue)) {
            throw 'GitHub CLI (gh) is required for live pull request resolution. Supply -ProviderRecordPath or install and configure gh separately.'
        }
        return
    }

    if (-not (Get-Command az -CommandType Application -ErrorAction SilentlyContinue)) {
        throw 'Azure CLI (az) is required for live pull request resolution. Supply -ProviderRecordPath or install and configure az separately.'
    }
    $previousNativePreference = $PSNativeCommandUseErrorActionPreference
    try {
        $PSNativeCommandUseErrorActionPreference = $false
        $null = & az extension show --name azure-devops --output none 2>$null
        $extensionExitCode = $LASTEXITCODE
    } finally {
        $PSNativeCommandUseErrorActionPreference = $previousNativePreference
    }
    if ($extensionExitCode -ne 0) {
        throw 'The Azure DevOps Azure CLI extension is required for live pull request resolution. Supply -ProviderRecordPath or install the extension separately.'
    }
}

$coordinates = Get-DocAuditPullRequestCoordinates -Url $Url
$record = if ($ProviderRecordPath) {
    Get-Content -LiteralPath $ProviderRecordPath -Raw | ConvertFrom-Json
} elseif ($coordinates.provider -ceq 'gitHub') {
    Assert-DocAuditProviderPrerequisite -Provider $coordinates.provider
    gh pr view $Url --json url,baseRefOid,headRefOid,baseRefName,headRefName,number |
        ConvertFrom-Json
} else {
    Assert-DocAuditProviderPrerequisite -Provider $coordinates.provider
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
$matchingRemote = Select-DocAuditMatchingRemote `
    -Coordinates $coordinates `
    -RemoteEntries $remoteEntries
$comparison = Resolve-DocAuditProviderComparison -Coordinates $coordinates -Record $record
$comparison.remoteName = $matchingRemote.name
$comparison.repositoryIdentity = $matchingRemote.repositoryIdentity
$comparison | ConvertTo-Json -Depth 10 -Compress
