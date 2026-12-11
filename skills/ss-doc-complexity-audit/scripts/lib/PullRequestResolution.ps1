#Requires -Version 7.6

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $true

# Defines provider-neutral PR coordinates and maps provider records to an exact Git comparison.
function Get-DocAuditPullRequestCoordinates {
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
    $azureHost = $uri.Host -in @('dev.azure.com', 'www.dev.azure.com') -or
        $uri.Host -like '*.visualstudio.com'
    if ($azureHost -and $gitIndex -ge 1 -and $parts.Count -eq $gitIndex + 4 -and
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
function Resolve-DocAuditProviderComparison {
    [CmdletBinding(PositionalBinding = $false)]
    param(
        [Parameter(Mandatory = $true)]
        [hashtable] $Coordinates,
        [Parameter(Mandatory = $true)]
        [psobject] $Record
    )

    $mapping = if ($Coordinates.provider -ceq 'gitHub') {
        if ($Record.PSObject.Properties.Name -contains 'number' -and
            [int64]$Record.number -ne $Coordinates.pullRequestId) {
            throw "GitHub provider record identifies pull request '$($Record.number)', not '$($Coordinates.pullRequestId)'."
        }
        @{
            baseCommit = [string]$Record.baseRefOid
            headCommit = [string]$Record.headRefOid
            baseRefName = [string]$Record.baseRefName
            headRefName = [string]$Record.headRefName
        }
    } elseif ($Coordinates.provider -ceq 'azureDevOps') {
        $recordPullRequestId = if ($Record.PSObject.Properties.Name -contains 'pullRequestId') {
            [string]$Record.pullRequestId
        } else {
            '<missing>'
        }
        if ($recordPullRequestId -ceq '<missing>' -or
            [int64]$recordPullRequestId -ne $Coordinates.pullRequestId) {
            throw "Azure DevOps provider record identifies pull request '$recordPullRequestId', not '$($Coordinates.pullRequestId)'."
        }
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
        throw 'Azure DevOps generated merge commit cannot supply a documentation-audit comparison endpoint.'
    }
    [ordered]@{
        provider = $Coordinates.provider
        repositoryIdentity = $Coordinates.repositoryIdentity
        baseCommit = $mapping.baseCommit
        headCommit = $mapping.headCommit
        baseRefName = $mapping.baseRefName
        headRefName = $mapping.headRefName
        comparison = 'merge-base'
    }
}

# Verifies that one local remote identifies the same provider repository as the PR URL.
function Assert-DocAuditRepositoryIdentity {
    [CmdletBinding(PositionalBinding = $false)]
    param(
        [Parameter(Mandatory = $true)]
        [hashtable] $Coordinates,
        [Parameter(Mandatory = $true)]
        [string[]] $RemoteUrls
    )

    $normalized = @($RemoteUrls | ForEach-Object {
        try {
            ConvertTo-DocAuditRepositoryIdentity -Url $_
        } catch {
            # Unrelated remotes are irrelevant when another configured remote matches.
        }
    })
    $expected = Get-DocAuditExpectedRepositoryIdentity -Coordinates $Coordinates
    if (-not ($normalized | Where-Object { $_ -ieq $expected })) {
        throw "Local Git remotes do not identify pull-request repository '$($Coordinates.repositoryIdentity)'."
    }
}

# Returns the canonical repository identity selected by one provider URL.
function Get-DocAuditExpectedRepositoryIdentity {
    [CmdletBinding(PositionalBinding = $false)]
    param(
        [Parameter(Mandatory = $true)]
        [hashtable] $Coordinates
    )

    if ($Coordinates.provider -ceq 'gitHub') {
        "github.com/$($Coordinates.repositoryIdentity)"
    } else {
        "$($Coordinates.organization)/$($Coordinates.project)/$($Coordinates.repository)"
    }
}

# Canonicalizes HTTPS, SSH URL, and SCP-like Git remotes without losing encoded path text.
function ConvertTo-DocAuditRepositoryIdentity {
    [CmdletBinding(PositionalBinding = $false)]
    param(
        [Parameter(Mandatory = $true)]
        [string] $Url
    )

    $text = $Url.Trim().TrimEnd('/')
    if ($text -match '^[^@/\s]+@([^:]+):(.+)$') {
        $hostName = $Matches[1]
        $path = $Matches[2]
    } elseif ($text -match '^[a-z][a-z0-9+.-]*://') {
        $uri = [Uri]$text
        $hostName = $uri.Host
        $path = $uri.AbsolutePath.TrimStart('/')
    } else {
        throw "Unsupported Git remote URL '$Url'."
    }
    $path = ([Uri]::UnescapeDataString($path) -replace '\.git$', '').Trim('/')
    $parts = @($path.Split('/', [StringSplitOptions]::RemoveEmptyEntries))
    if ($hostName -ieq 'github.com' -or $hostName -ieq 'www.github.com') {
        if ($parts.Count -ne 2) {
            throw "GitHub remote '$Url' does not identify one owner/repository."
        }
        return "$($hostName.ToLowerInvariant())/$($parts -join '/')"
    }
    if ($hostName -ieq 'ssh.dev.azure.com' -and $parts.Count -ge 4 -and $parts[0] -ieq 'v3') {
        return "$($parts[1])/$($parts[2])/$($parts[3])"
    }
    if ($hostName -like '*.visualstudio.com') {
        $organization = $hostName.Split('.')[0]
        $gitIndex = [Array]::IndexOf($parts, '_git')
        if ($gitIndex -ne 1 -or $parts.Count -ne 3) {
            throw "Azure DevOps remote '$Url' does not identify one project/repository."
        }
        return "$organization/$($parts[0])/$($parts[2])"
    }
    if ($hostName -ieq 'dev.azure.com' -or $hostName -ieq 'www.dev.azure.com') {
        $gitIndex = [Array]::IndexOf($parts, '_git')
        if ($gitIndex -ne 2 -or $parts.Count -ne 4) {
            throw "Azure DevOps remote '$Url' does not identify one organization/project/repository."
        }
        return "$($parts[0])/$($parts[1])/$($parts[3])"
    }
    throw "Unsupported Git remote host '$hostName'."
}
