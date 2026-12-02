#Requires -Version 7.6

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $true

# Defines provider-neutral PR coordinates and maps provider records to an exact Git comparison.
function Get-TestAuditPullRequestCoordinates {
    [CmdletBinding(PositionalBinding = $false)]
    param(
        [Parameter(Mandatory = $true)]
        [string] $Url
    )

    $uri = [Uri]$Url
    if ($uri.Scheme -ne 'https' -or -not [string]::IsNullOrEmpty($uri.UserInfo)) {
        throw 'Pull request URL must be an HTTPS URL without credentials.'
    }
    $parts = @($uri.AbsolutePath.Trim('/').Split('/', [StringSplitOptions]::RemoveEmptyEntries) |
        ForEach-Object { [Uri]::UnescapeDataString($_) })
    if ($uri.Host -in @('github.com', 'www.github.com') -and $parts.Count -eq 4 -and
        $parts[2] -ceq 'pull') {
        return @{
            provider = 'gitHub'
            repositoryIdentity = "$($parts[0])/$($parts[1])"
            owner = $parts[0]
            repository = $parts[1]
            pullRequestId = [int64]$parts[3]
            browserUrl = $Url
        }
    }

    $gitIndex = [Array]::IndexOf($parts, '_git')
    if ($gitIndex -ge 1 -and $parts.Count -eq $gitIndex + 4 -and
        $parts[$gitIndex + 2] -ceq 'pullrequest') {
        $organization = if ($uri.Host -in @('dev.azure.com', 'www.dev.azure.com')) {
            $parts[0]
        } else {
            $uri.Host.Split('.')[0]
        }
        $projectIndex = $gitIndex - 1
        $repository = $parts[$gitIndex + 1]
        $project = $parts[$projectIndex]
        $collectionPath = if ($projectIndex -gt 0) {
            @($parts[0..($projectIndex - 1)]) -join '/'
        } else {
            ''
        }
        $collectionUrl = if ($collectionPath) {
            "$($uri.Scheme)://$($uri.Authority)/$collectionPath"
        } else {
            "$($uri.Scheme)://$($uri.Authority)"
        }
        return @{
            provider = 'azureDevOps'
            repositoryIdentity = "$organization/$project/$repository"
            organization = $organization
            collectionUrl = $collectionUrl
            project = $project
            repository = $repository
            pullRequestId = [int64]$parts[$gitIndex + 3]
            browserUrl = $Url
        }
    }
    throw 'URL is not a supported GitHub or Azure DevOps pull request.'
}

# Maps captured provider JSON to exact source and target commits, excluding merge commits.
function Resolve-TestAuditProviderComparison {
    [CmdletBinding(PositionalBinding = $false)]
    param(
        [Parameter(Mandatory = $true)]
        [hashtable] $Coordinates,
        [Parameter(Mandatory = $true)]
        [psobject] $Record
    )

    $mapping = if ($Coordinates.provider -ceq 'gitHub') {
        $recordRepository = $Record.baseRepository.nameWithOwner
        if ([string]::IsNullOrWhiteSpace($recordRepository) -or
            $recordRepository -ine $Coordinates.repositoryIdentity) {
            throw "GitHub provider record identifies repository '$recordRepository', not '$($Coordinates.repositoryIdentity)'."
        }
        @{
            baseCommit = [string]$Record.baseRefOid
            headCommit = [string]$Record.headRefOid
            baseRefName = [string]$Record.baseRefName
            headRefName = [string]$Record.headRefName
        }
    } elseif ($Coordinates.provider -ceq 'azureDevOps') {
        $recordRepository = [string]$Record.repository.name
        $recordProject = [string]$Record.repository.project.name
        if ($recordRepository -ine $Coordinates.repository -or
            $recordProject -ine $Coordinates.project) {
            throw "Azure DevOps provider record identifies '$recordProject/$recordRepository', not '$($Coordinates.project)/$($Coordinates.repository)'."
        }
        @{
            baseCommit = [string]$Record.lastMergeTargetCommit.commitId
            headCommit = [string]$Record.lastMergeSourceCommit.commitId
            baseRefName = [string]$Record.targetRefName
            headRefName = [string]$Record.sourceRefName
        }
    } else {
        throw "Unsupported pull request provider '$($Coordinates.provider)'."
    }
    foreach ($property in @('baseCommit', 'headCommit')) {
        if ($mapping[$property] -notmatch '^[0-9a-fA-F]{40}$|^[0-9a-fA-F]{64}$') {
            throw "Provider comparison '$property' is not a full Git object ID."
        }
    }
    $generatedMergeCommit = if ($Coordinates.provider -ceq 'azureDevOps' -and
        $Record.PSObject.Properties.Name -contains 'lastMergeCommit' -and
        $Record.lastMergeCommit) {
        [string]$Record.lastMergeCommit.commitId
    } else {
        ''
    }
    if ($Coordinates.provider -ceq 'azureDevOps' -and $generatedMergeCommit -and
        ([string]::Equals(
                $mapping.baseCommit,
                $generatedMergeCommit,
                [StringComparison]::OrdinalIgnoreCase
            ) -or [string]::Equals(
                $mapping.headCommit,
                $generatedMergeCommit,
                [StringComparison]::OrdinalIgnoreCase
            ))) {
        throw 'Azure DevOps generated merge commit cannot supply a test-audit comparison endpoint.'
    }
    [ordered]@{
        provider = $Coordinates.provider
        repositoryIdentity = $Coordinates.repositoryIdentity
        baseCommit = $mapping.baseCommit
        headCommit = $mapping.headCommit
        baseRefName = $mapping.baseRefName
        headRefName = $mapping.headRefName
    }
}

# Verifies that one local remote identifies the same provider repository as the PR URL.
function Assert-TestAuditRepositoryIdentity {
    [CmdletBinding(PositionalBinding = $false)]
    param(
        [Parameter(Mandatory = $true)]
        [hashtable] $Coordinates,
        [Parameter(Mandatory = $true)]
        [string[]] $RemoteUrls
    )

    $normalized = @($RemoteUrls | ForEach-Object {
        $url = $_.Trim().TrimEnd('/') -replace '\s', ''
        $url = $url -replace '\.git$', ''
        if ($url -match '^(https?)://[^@]+@(.+)$') {
            "$($Matches[1])://$($Matches[2])"
        } else {
            $url
        }
    })
    $expected = if ($Coordinates.provider -ceq 'gitHub') {
        @(
            "https://github.com/$($Coordinates.repositoryIdentity)",
            "git@github.com:$($Coordinates.repositoryIdentity)"
        )
    } else {
        @(
            "https://dev.azure.com/$($Coordinates.organization)/$($Coordinates.project)/_git/$($Coordinates.repository)",
            "https://$($Coordinates.organization).visualstudio.com/$($Coordinates.project)/_git/$($Coordinates.repository)",
            "ssh://git@ssh.dev.azure.com/v3/$($Coordinates.organization)/$($Coordinates.project)/$($Coordinates.repository)",
            "git@ssh.dev.azure.com:v3/$($Coordinates.organization)/$($Coordinates.project)/$($Coordinates.repository)"
        )
    }
    $expected = @($expected | ForEach-Object { $_.ToLowerInvariant() })
    if (-not ($normalized | Where-Object {
        $value = $_.ToLowerInvariant()
        $expected | Where-Object { $value.EndsWith($_) }
    })) {
        throw "Local Git remotes do not identify pull-request repository '$($Coordinates.repositoryIdentity)'."
    }
}
