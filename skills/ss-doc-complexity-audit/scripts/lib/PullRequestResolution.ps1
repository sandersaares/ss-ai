#Requires -Version 7.6

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $true

# Defines provider-neutral PR coordinates and resolves source and target commits for merge-base comparison.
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
            repositorySlug = "$($parts[0])/$($parts[1])"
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
            repositorySlug = "$organization/$project/$repository"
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

# Validates captured provider JSON and prepares source and target commits for downstream merge-base attribution.
function Resolve-DocAuditProviderComparison {
    [CmdletBinding(PositionalBinding = $false)]
    param(
        [Parameter(Mandatory = $true)]
        [hashtable] $Coordinates,
        [Parameter(Mandatory = $true)]
        [psobject] $Record
    )

    $mapping = if ($Coordinates.provider -ceq 'gitHub') {
        $recordUrl = if ($Record.PSObject.Properties.Name -contains 'url') {
            [string]$Record.url
        } else {
            ''
        }
        if (-not $recordUrl) {
            throw 'GitHub provider record is missing its full pull request URL.'
        }
        $recordCoordinates = Get-DocAuditPullRequestCoordinates -Url $recordUrl
        if ($recordCoordinates.provider -cne 'gitHub' -or
            $recordCoordinates.repositorySlug -ine $Coordinates.repositorySlug -or
            $recordCoordinates.pullRequestId -ne $Coordinates.pullRequestId) {
            throw "GitHub provider record identifies '$recordUrl', not the requested pull request."
        }
        if ($Record.PSObject.Properties.Name -contains 'number' -and
            [int64]$Record.number -ne $Coordinates.pullRequestId) {
            throw "GitHub provider record number '$($Record.number)' conflicts with '$recordUrl'."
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
        $recordRepositoryUrl = if ($Record.repository.PSObject.Properties.Name -contains 'remoteUrl') {
            [string]$Record.repository.remoteUrl
        } else {
            ''
        }
        if (-not $recordRepositoryUrl) {
            throw 'Azure DevOps provider record is missing its canonical repository URL.'
        }
        $recordRepositoryIdentity = ConvertTo-DocAuditRepositoryIdentity `
            -Url $recordRepositoryUrl
        $expectedRepositoryIdentity = Get-DocAuditExpectedRepositoryIdentity `
            -Coordinates $Coordinates
        $recordRepository = [string]$Record.repository.name
        $recordProject = [string]$Record.repository.project.name
        if ($recordRepositoryIdentity -ine $expectedRepositoryIdentity -or
            $recordRepository -ine $Coordinates.repository -or
            $recordProject -ine $Coordinates.project) {
            throw "Azure DevOps provider record identifies '$recordRepositoryIdentity', not '$expectedRepositoryIdentity'."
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
        repositoryIdentity = Get-DocAuditExpectedRepositoryIdentity -Coordinates $Coordinates
        baseCommit = $mapping.baseCommit
        headCommit = $mapping.headCommit
        baseRefName = $mapping.baseRefName
        headRefName = $mapping.headRefName
        comparison = 'merge-base'
    }
}

# Selects the first local remote that identifies the same provider repository as the PR URL.
function Select-DocAuditMatchingRemote {
    [CmdletBinding(PositionalBinding = $false)]
    param(
        [Parameter(Mandatory = $true)]
        [hashtable] $Coordinates,
        [Parameter(Mandatory = $true)]
        [psobject[]] $RemoteEntries
    )

    $expected = Get-DocAuditExpectedRepositoryIdentity -Coordinates $Coordinates
    foreach ($entry in $RemoteEntries) {
        try {
            $identity = ConvertTo-DocAuditRepositoryIdentity -Url $entry.url
        } catch {
            # A remote in another supported or unrelated form cannot match this repository.
            continue
        }
        if ($identity -ieq $expected) {
            return [pscustomobject]@{
                name = $entry.name
                repositoryIdentity = $identity
            }
        }
    }
    throw "No named Git remote matches pull-request repository '$($Coordinates.repositorySlug)'."
}

# Returns the canonical repository identity selected by one provider URL.
function Get-DocAuditExpectedRepositoryIdentity {
    [CmdletBinding(PositionalBinding = $false)]
    param(
        [Parameter(Mandatory = $true)]
        [hashtable] $Coordinates
    )

    if ($Coordinates.provider -ceq 'gitHub') {
        "github.com/$($Coordinates.repositorySlug)"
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
        return "github.com/$($parts -join '/')"
    }
    if ($hostName -ieq 'ssh.dev.azure.com' -and $parts.Count -ge 4 -and $parts[0] -ieq 'v3') {
        return "$($parts[1])/$($parts[2])/$($parts[3])"
    }
    if ($hostName -like '*.visualstudio.com') {
        $organization = $hostName.Split('.')[0]
        $gitIndex = [Array]::IndexOf($parts, '_git')
        $projectIndex = if ($parts.Count -ge 1 -and $parts[0] -ieq 'DefaultCollection') {
            1
        } else {
            0
        }
        if ($gitIndex -ne ($projectIndex + 1) -or $parts.Count -ne ($gitIndex + 2)) {
            throw "Azure DevOps remote '$Url' does not identify one project/repository."
        }
        return "$organization/$($parts[$projectIndex])/$($parts[$gitIndex + 1])"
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
