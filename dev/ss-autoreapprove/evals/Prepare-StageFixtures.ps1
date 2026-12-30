#Requires -Version 7.6

<#
.SYNOPSIS
    Prepares schema-authentic ss-autoreapprove stage workspaces with the real utility.
#>
[CmdletBinding(PositionalBinding = $false)]
param(
    [Parameter(Mandatory)]
    [ValidateSet('workflow')]
    [string] $Lane,

    [string[]] $TaskId,

    [string] $OutputRoot
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $true

# Reads evaluator-owned JSON with an actionable missing-file boundary.
function Read-StageJson {
    [CmdletBinding(PositionalBinding = $false)]
    param([Parameter(Mandatory)][string] $Path)

    if (-not [IO.File]::Exists($Path)) {
        throw "Required JSON file is missing: $Path"
    }
    return [IO.File]::ReadAllText($Path) | ConvertFrom-Json -AsHashtable
}

# Publishes one complete fixture document beneath a prepared task workspace.
function Write-StageJson {
    [CmdletBinding(PositionalBinding = $false)]
    param(
        [Parameter(Mandatory)][string] $Path,
        [Parameter(Mandatory)][AllowNull()][object] $Value
    )

    $parent = Split-Path -Parent $Path
    if (-not [IO.Directory]::Exists($parent)) {
        $null = [IO.Directory]::CreateDirectory($parent)
    }
    $Value | ConvertTo-Json -Depth 100 | Set-Content -LiteralPath $Path
}

# Runs the real utility while preserving native diagnostics before JSON parsing.
function Invoke-StageUtility {
    [CmdletBinding(PositionalBinding = $false)]
    param(
        [Parameter(Mandatory)][string] $Utility,
        [Parameter(Mandatory)][string[]] $Arguments
    )

    $previousNativeErrorPreference = $PSNativeCommandUseErrorActionPreference
    try {
        $PSNativeCommandUseErrorActionPreference = $false
        $output = @(& $Utility @Arguments 2>&1) -join [Environment]::NewLine
        $exitCode = $LASTEXITCODE
    } finally {
        $PSNativeCommandUseErrorActionPreference = $previousNativeErrorPreference
    }
    if ($exitCode -ne 0) {
        throw "ss-ai failed for '$($Arguments -join ' ')': $output"
    }
    if ([string]::IsNullOrWhiteSpace($output)) {
        return $null
    }
    try {
        return $output | ConvertFrom-Json -AsHashtable
    } catch {
        throw "ss-ai emitted invalid JSON for '$($Arguments -join ' ')': $output"
    }
}

# Retains a bounded exclusive lock across one sibling preparation transaction.
function Open-RetainedFileLock {
    [CmdletBinding(PositionalBinding = $false)]
    param([Parameter(Mandatory)][string] $Path)

    $parent = Split-Path -Parent $Path
    if (-not [IO.Directory]::Exists($parent)) {
        $null = [IO.Directory]::CreateDirectory($parent)
    }
    $lastError = $null
    for ($attempt = 0; $attempt -lt 100; $attempt++) {
        try {
            return [IO.File]::Open(
                $Path,
                [IO.FileMode]::OpenOrCreate,
                [IO.FileAccess]::ReadWrite,
                [IO.FileShare]::None
            )
        } catch [IO.IOException] {
            $lastError = $_.Exception
            $contentionHResults = @(
                0x80070020, # ERROR_SHARING_VIOLATION
                0x80070021  # ERROR_LOCK_VIOLATION
            )
            if (-not $IsWindows) {
                # Unix file-lock open failures report EAGAIN, EACCES, or EWOULDBLOCK
                # through these HRESULT mappings.
                $contentionHResults += @(0x80070005, 0x8007000b, 0x8007000d)
            }
            if ($_.Exception.HResult -notin $contentionHResults) {
                throw
            }
            Start-Sleep -Milliseconds 50
        }
    }
    throw "Could not acquire '$Path' after bounded retries: $lastError"
}

# Compiles and caches immutable offline provider shims for concurrent evaluators.
function Get-StageShimDirectory {
    [CmdletBinding(PositionalBinding = $false)]
    param(
        [Parameter(Mandatory)][string] $Repository
    )

    $inputs = @(
        (Join-Path $PSScriptRoot 'shims\gh-shim.rs'),
        (Join-Path $PSScriptRoot 'shims\git-shim.rs')
    ) + @(
        'approval-policy.graphql',
        'approval-history.graphql',
        'commits.graphql',
        'approval-commits.graphql'
    | ForEach-Object { Join-Path $Repository "packages\ss-ai-review\src\$_" })
    $hashInput = foreach ($path in $inputs) {
        (Get-FileHash -LiteralPath $path -Algorithm SHA256).Hash
    }
    $bytes = [Text.Encoding]::UTF8.GetBytes(($hashInput -join ''))
    $key = [Convert]::ToHexString([Security.Cryptography.SHA256]::HashData($bytes)).ToLowerInvariant()
    $cache = Join-Path ([IO.Path]::GetTempPath()) "ss-autoreapprove-eval-shims-$key"
    $lock = Open-RetainedFileLock -Path "$cache.lock"
    try {
        $null = [IO.Directory]::CreateDirectory($cache)
        $extension = if ($IsWindows) { '.exe' } else { '' }
        $required = @("gh$extension", "git$extension")
        if (@($required | Where-Object { -not [IO.File]::Exists((Join-Path $cache $_)) }).Count -gt 0) {
            $rustc = (Get-Command rustc -CommandType Application -ErrorAction Stop |
                Select-Object -First 1).Source
            $staging = Join-Path $cache "staging-$PID"
            Remove-Item -LiteralPath $staging -Recurse -Force -ErrorAction SilentlyContinue
            $null = [IO.Directory]::CreateDirectory($staging)
            try {
                & $rustc --edition 2024 (Join-Path $PSScriptRoot 'shims\gh-shim.rs') `
                    -o (Join-Path $staging "gh$extension")
                & $rustc --edition 2024 (Join-Path $PSScriptRoot 'shims\git-shim.rs') `
                    -o (Join-Path $staging "git$extension")
                foreach ($name in $required) {
                    Move-Item -LiteralPath (Join-Path $staging $name) `
                        -Destination (Join-Path $cache $name) -Force
                }
            } finally {
                Remove-Item -LiteralPath $staging -Recurse -Force -ErrorAction SilentlyContinue
            }
        }
    } finally {
        $lock.Dispose()
    }
    return $cache
}

# Builds the temporary local Git graph that supplies exact old and current commits.
function New-ScenarioRepository {
    [CmdletBinding(PositionalBinding = $false)]
    param(
        [Parameter(Mandatory)][System.Collections.IDictionary] $Scenario,
        [Parameter(Mandatory)][string] $Root,
        [Parameter(Mandatory)][string] $RealGit
    )

    $work = Join-Path $Root 'repository-work'
    $bare = Join-Path $Root 'repository.git'
    $null = [IO.Directory]::CreateDirectory($work)
    $savedAuthorDate = $env:GIT_AUTHOR_DATE
    $savedCommitterDate = $env:GIT_COMMITTER_DATE
    Push-Location -LiteralPath $work
    try {
        & $RealGit init --quiet --initial-branch=main
        & $RealGit config user.email evaluation@example.invalid
        & $RealGit config user.name 'Evaluation Fixture'
        foreach ($entry in $Scenario.oldFiles.GetEnumerator()) {
            $path = Join-Path $work $entry.Key
            $null = [IO.Directory]::CreateDirectory((Split-Path -Parent $path))
            [IO.File]::WriteAllText($path, [string]$entry.Value)
        }
        & $RealGit add .
        $baseDate = [DateTimeOffset]::UtcNow.AddDays(-3).ToString('O')
        $headDate = [DateTimeOffset]::UtcNow.AddHours(-1).ToString('O')
        $env:GIT_AUTHOR_DATE = $baseDate
        $env:GIT_COMMITTER_DATE = $baseDate
        & $RealGit commit --quiet -m 'Previously approved'
        $base = (& $RealGit rev-parse HEAD).Trim()
        & $RealGit rm --quiet -r --ignore-unmatch .
        foreach ($entry in $Scenario.newFiles.GetEnumerator()) {
            $path = Join-Path $work $entry.Key
            $null = [IO.Directory]::CreateDirectory((Split-Path -Parent $path))
            [IO.File]::WriteAllText($path, [string]$entry.Value)
        }
        & $RealGit add -A
        $env:GIT_AUTHOR_DATE = $headDate
        $env:GIT_COMMITTER_DATE = $headDate
        & $RealGit commit --quiet -m 'Current source change'
        $head = (& $RealGit rev-parse HEAD).Trim()
        $committedDate = (& $RealGit show -s --format=%cI HEAD).Trim()
        & $RealGit clone --quiet --bare $work $bare
    } finally {
        $env:GIT_AUTHOR_DATE = $savedAuthorDate
        $env:GIT_COMMITTER_DATE = $savedCommitterDate
        Pop-Location
    }
    return @{ bare = $bare; base = $base; head = $head; committedDate = $committedDate }
}

# Encodes service response bodies so the Rust shim can read one exact JSON map.
function ConvertTo-ResponseMap {
    [CmdletBinding(PositionalBinding = $false)]
    param([Parameter(Mandatory)][System.Collections.IDictionary] $Responses)

    $encoded = [ordered]@{}
    foreach ($entry in $Responses.GetEnumerator()) {
        if ($null -eq $entry.Value) {
            throw "Fixture response '$($entry.Key)' is null."
        }
        $text = [string]$entry.Value
        $encoded[[string]$entry.Key] = [Convert]::ToBase64String(
            [Text.Encoding]::UTF8.GetBytes($text)
        )
    }
    return $encoded
}

# Recomputes the production snapshot envelope digest from persisted bytes.
function Get-InspectionSnapshotDigest {
    [CmdletBinding(PositionalBinding = $false)]
    param([Parameter(Mandatory)][string] $RunPath)

    $node = (Get-Command node -CommandType Application -ErrorAction Stop |
        Select-Object -First 1).Source
    $source = @'
const crypto = require('crypto');
const fs = require('fs');
const run = JSON.parse(fs.readFileSync(process.argv[1], 'utf8'));
const inspection = run.inventory[0].inspection;
const sort = item => Array.isArray(item)
  ? item.map(sort)
  : item !== null && typeof item === 'object'
    ? Object.fromEntries(Object.keys(item).sort().map(key => [key, sort(item[key])]))
    : item;
const envelope = sort({
  capturedAt: inspection.capturedAt,
  evidence: inspection.evidence
});
process.stdout.write(
  crypto.createHash('sha256').update(JSON.stringify(envelope)).digest('hex')
);
'@
    return (& $node -e $source $RunPath).Trim()
}

# Replaces GitHub discovery evidence with one validated inspected ADO observation.
function Convert-InspectedRunToAdo {
    [CmdletBinding(PositionalBinding = $false)]
    param(
        [Parameter(Mandatory)][string] $RunPath,
        [Parameter(Mandatory)][System.Collections.IDictionary] $Scenario,
        [Parameter(Mandatory)][System.Collections.IDictionary] $Git
    )

    $run = Read-StageJson -Path $RunPath
    $entry = $run.inventory[0]
    $account = [string]$Scenario.accountId
    $repositoryId = '20000000-0000-4000-8000-000000000002'
    $headDate = [DateTimeOffset]::Parse([string]$Git.committedDate)
    $approvalDate = $headDate.AddDays(-2).UtcDateTime.ToString('O')
    $voteDate = $headDate.AddDays(-2).AddMinutes(1).UtcDateTime.ToString('O')
    $pushDate = $headDate.UtcDateTime.ToString('O')
    $pullRequest = [ordered]@{
        targetRefName = 'refs/heads/main'
        repository = @{
            id = $repositoryId
            project = @{ id = '30000000-0000-4000-8000-000000000002' }
        }
        isDraft = $false; pullRequestId = [int]$Scenario.pullRequestId
        sourceRefName = 'refs/heads/feature'; status = 'active'
    }
    $reviewers = @(@{
        id = $account; vote = 10; isFlagged = $false; hasDeclined = $false
    })
    $iterations = @(
        @{
            id = 1; createdDate = $approvalDate
            sourceRefCommit = @{ commitId = [string]$Git.base }
        },
        @{
            id = 2; createdDate = $pushDate
            sourceRefCommit = @{ commitId = [string]$Git.head }
        }
    )
    $threads = @(
        @{
            id = 1; publishedDate = $approvalDate; comments = @(
                @{ id = 1; commentType = 'system'; publishedDate = $approvalDate }
            )
            properties = @{
                CodeReviewThreadType = @{
                    '$type' = 'System.String'; '$value' = 'ReviewersUpdate'
                }
                CodeReviewReviewersUpdatedNumAdded = @{
                    '$type' = 'System.Int32'; '$value' = 1
                }
                CodeReviewReviewersUpdatedNumRemoved = @{
                    '$type' = 'System.Int32'; '$value' = 0
                }
                CodeReviewReviewersUpdatedNumChanged = @{
                    '$type' = 'System.Int32'; '$value' = 0
                }
                CodeReviewReviewersUpdatedNumDeclined = @{
                    '$type' = 'System.Int32'; '$value' = 0
                }
                CodeReviewReviewersUpdatedAddedIdentity = @{
                    '$type' = 'System.String'; '$value' = '1'
                }
                CodeReviewReviewersUpdatedByIdentity = @{
                    '$type' = 'System.String'; '$value' = '1'
                }
            }
            identities = @{ '1' = @{ id = $account } }
        },
        @{
            id = 2; publishedDate = $voteDate ; comments = @(
                @{ id = 2; commentType = 'system'; publishedDate = $voteDate }
            )
            properties = @{
                CodeReviewThreadType = @{
                    '$type' = 'System.String'; '$value' = 'VoteUpdate'
                }
                CodeReviewVoteResult = @{ '$type' = 'System.String'; '$value' = '10' }
                CodeReviewVotedByIdentity = @{
                    '$type' = 'System.String'; '$value' = '1'
                }
                CodeReviewVotedByInitiatorIdentity = @{
                    '$type' = 'System.String'; '$value' = '1'
                }
            }
            identities = @{ '1' = @{ id = $account } }
        }
    )
    $threads += @(
        @{
            id = 8; publishedDate = $headDate.AddDays(-1).ToString('O'); status = 'closed'
            comments = @(
                @{
                    id = 11; commentType = 'text'
                    content = [string](
                        @($Scenario.selfRequests | Where-Object {
                            [string]$_.providerCommentId -ceq 'ado:thread:8:comment:11'
                        })[0].body
                    )
                    author = @{ id = $account; uniqueName = 'reviewer@example.invalid' }
                    publishedDate = $headDate.AddDays(-1).ToString('O')
                    lastContentUpdatedDate = $headDate.AddDays(-1).ToString('O')
                },
                @{
                    id = 12; commentType = 'text'
                    content = [string](
                        @($Scenario.selfRequests | Where-Object {
                            [string]$_.providerCommentId -ceq 'ado:thread:8:comment:12'
                        })[0].body
                    )
                    author = @{ id = $account; uniqueName = 'reviewer@example.invalid' }
                    publishedDate = $headDate.AddDays(-1).AddMinutes(1).ToString('O')
                    lastContentUpdatedDate = $headDate.AddDays(-1).AddMinutes(1).ToString('O')
                },
                @{
                    id = 20; commentType = 'text'; content = 'External request.'
                    author = @{ id = 'external'; uniqueName = 'external@example.invalid' }
                    publishedDate = $headDate.AddDays(-1).AddMinutes(2).ToString('O')
                    lastContentUpdatedDate = $headDate.AddDays(-1).AddMinutes(2).ToString('O')
                }
            )
            properties = @{}
        },
        @{
            id = 9; publishedDate = $headDate.AddDays(-1).AddHours(1).ToString('O'); status = 'closed'
            comments = @(
                @{
                    id = 13; commentType = 'text'
                    content = [string](
                        @($Scenario.selfRequests | Where-Object {
                            [string]$_.providerCommentId -ceq 'ado:thread:9:comment:13'
                        })[0].body
                    )
                    author = @{ id = $account; uniqueName = 'reviewer@example.invalid' }
                    publishedDate = $headDate.AddDays(-1).AddHours(1).ToString('O')
                    lastContentUpdatedDate = $headDate.AddDays(-1).AddHours(1).ToString('O')
                }
            )
            properties = @{}
        }
    )
    $policy = @{
        id = 7; isEnabled = $true; isBlocking = $true
        type = @{ id = 'fa4e907d-c16b-4a4c-9dfa-4906e5d171dd' }
        settings = @{
            minimumApproverCount = 1; requireVoteOnLastIteration = $true
        }
    }
    $observation = [ordered]@{
        scope = 'history'; pullRequest = $pullRequest
        sourceCommit = [string]$Git.head; reviewers = $reviewers
        iterations = $iterations; threads = $threads; policies = @($policy)
        evaluations = @(@{
            evaluationId = 'evaluation-7'; configuration = $policy; status = 'approved'
        })
    }
    $evidence = ([ordered]@{ platform = 'azureDevOps'; observation = $observation } |
        ConvertTo-Json -Compress -Depth 100 | ConvertFrom-Json -AsHashtable)
    $capturedAt = [DateTimeOffset]::UtcNow.ToString('O')
    $decision = @{
        status = 'assessmentRequired'
        anchor = @{
            reviewId = '2'; sourceCommit = [string]$Git.base
            submittedAt = $voteDate; restReviewId = $null
        }
        approvalEventId = '2'
    }
    $run.platform = 'azureDevOps'
    $run.state = 'processing'
    $run.repositoryUrl = 'https://dev.azure.com/example/Project/_git/repository'
    $run.repositoryId = $repositoryId
    $run.accountId = $account
    $entry.url = 'https://dev.azure.com/example/Project/_git/repository/pullrequest/401'
    $entry.inspection.capturedAt = $capturedAt
    $entry.inspection.snapshotDigest = ''
    $entry.inspection.evidence = $evidence
    $entry.inspection.decision = $decision
    $entry.inspection.error = $null
    Write-StageJson -Path $RunPath -Value $run
    $written = $null
    $writtenInspection = $null
    for ($attempt = 0; $attempt -lt 2; $attempt++) {
        $written = Read-StageJson -Path $RunPath
        $writtenInspection = $written.inventory[0].inspection
        $expectedDigest = Get-InspectionSnapshotDigest -RunPath $RunPath
        if ([string]$writtenInspection.snapshotDigest -ceq $expectedDigest) {
            break
        }
        $writtenInspection.snapshotDigest = $expectedDigest
        Write-StageJson -Path $RunPath -Value $written
    }
    $verified = Read-StageJson -Path $RunPath
    $verifiedInspection = $verified.inventory[0].inspection
    if ([string]$verifiedInspection.snapshotDigest -cne
        (Get-InspectionSnapshotDigest -RunPath $RunPath)) {
        throw 'ADO inspection digest did not stabilize.'
    }
    return [string]$writtenInspection.snapshotDigest
}

# Projects one declarative scenario into the exact read-only GitHub routes.
function New-GithubResponseMap {
    [CmdletBinding(PositionalBinding = $false)]
    param(
        [Parameter(Mandatory)][string] $RepositoryName,
        [Parameter(Mandatory)][System.Collections.IDictionary] $Scenario,
        [Parameter(Mandatory)][System.Collections.IDictionary] $Git
    )

    $number = [int]$Scenario.pullRequestId
    $repositoryId = $number + 1000
    $githubAccountId = 42
    [void][int]::TryParse([string]$Scenario.accountId, [ref]$githubAccountId)
    $selfRequests = if ($Scenario.Contains('selfRequests') -and
        $null -ne $Scenario.selfRequests) {
        @($Scenario.selfRequests | Where-Object { $null -ne $_ })
    } else {
        @()
    }
    $prefix = "repos/example/$RepositoryName"
    $headDate = [DateTimeOffset]::Parse([string]$Git.committedDate)
    $submitted = $headDate.AddDays(-2).ToString('O')
    $requestDate = $headDate.AddDays(-1).ToString('O')
    $dismissed = $headDate.AddHours(-12).ToString('O')
    $committed = [string]$Git.committedDate
    $pull = [ordered]@{
        number = $number; state = 'open'; draft = $false; title = [string]$Scenario.title; body = ''
        user = $Scenario.author
        head = @{ sha = $Git.head; ref = "pr-$number"; repo = @{ id = $repositoryId } }
        base = @{ sha = $Git.base; ref = 'main'; repo = @{ id = $repositoryId } }
    }
    $reviewBodies = @($selfRequests | Where-Object {
        [string]$_.kind -ceq 'githubReview'
    } | ForEach-Object { [string]$_.body })
    $reviewBody = if ($reviewBodies.Count -gt 0) { $reviewBodies[0] } else { '' }
    $reviews = @(
        [ordered]@{
            id = 8; node_id = "PRR_$number"; state = 'DISMISSED'
            body = $reviewBody
            commit_id = $Git.base; submitted_at = $submitted
            user = @{ id = $githubAccountId; node_id = 'U_reviewer'; type = 'User' }
        }
    )
    $reviewComments = @(
        foreach ($comment in @($Scenario.discussion.reviewComments)) {
            if ($comment.ContainsKey('deleted') -and $comment.deleted) {
                continue
            }
            $actorId = if ($comment.ContainsKey('isAuthoredBySelf') -and
                $comment.isAuthoredBySelf -eq $true) { $githubAccountId }
                elseif ($comment.ContainsKey('isAuthoredBySelf') -and
                    $null -eq $comment.isAuthoredBySelf) { $null } else { 99 }
            $item = [ordered]@{
                id = [int]$comment.id; body = [string]$comment.body
                path = 'src/format.rs'; commit_id = $Git.head; original_commit_id = $Git.base
                line = 1; original_line = 1; side = 'RIGHT'; start_line = $null; start_side = $null
                created_at = $submitted; updated_at = $submitted
                user = if ($null -eq $actorId) { $null } else {
                    @{ id = $actorId; login = if ($actorId -eq $githubAccountId) {
                        'reviewer'
                    } else { 'other' }; type = 'User' }
                }
            }
            if ($comment.ContainsKey('in_reply_to_id')) {
                $item.in_reply_to_id = $comment.in_reply_to_id
            }
            $item
        }
        foreach ($request in @(@($selfRequests) | Where-Object {
            [string]$_.kind -ceq 'githubReviewComment'
        })) {
            [ordered]@{
                id = [int]([regex]::Match([string]$request.providerCommentId, '\d+$').Value)
                body = [string]$request.body; path = 'src/api.rs'
                commit_id = $Git.head; original_commit_id = $Git.base
                line = 1; original_line = 1; side = 'RIGHT'; start_line = $null
                start_side = $null; in_reply_to_id = $null
                pull_request_review_id = 8
                created_at = $requestDate; updated_at = $requestDate; deleted = $false
                user = @{ id = $githubAccountId; login = 'reviewer'; type = 'User' }
            }
        }
    )
    $issueComments = @(
        $scenarioIssueComments = if (
            $Scenario.discussion.Contains('issueComments') -and
            $null -ne $Scenario.discussion.issueComments
        ) {
            @($Scenario.discussion.issueComments)
        } else {
            @()
        }
        foreach ($comment in $scenarioIssueComments) {
            if ($comment.ContainsKey('deleted') -and $comment.deleted) {
                continue
            }
            $authorType = if ($comment.ContainsKey('authorType')) {
                [string]$comment.authorType
            } else {
                'User'
            }
            $authorId = if ($comment.ContainsKey('authorId')) {
                [int]$comment.authorId
            } else {
                99
            }
            [ordered]@{
                id = [int]$comment.id
                node_id = "IC_$([int]$comment.id)"
                body = [string]$comment.body
                created_at = $requestDate
                updated_at = $requestDate
                user = @{
                    id = $authorId
                    login = if ($authorType -ceq 'Bot') { 'external-bot[bot]' } else { 'external-user' }
                    type = $authorType
                }
            }
        }
        foreach ($request in @($selfRequests | Where-Object {
            [string]$_.kind -ceq 'githubIssueComment'
        })) {
            [ordered]@{
                id = [int]([regex]::Match([string]$request.providerCommentId, '\d+$').Value)
                node_id = "IC_$number"; body = [string]$request.body; created_at = $requestDate
                updated_at = $requestDate
                user = @{
                    id = $githubAccountId; login = 'reviewer'
                    type = if ($request.authorType) { [string]$request.authorType } else { 'User' }
                }
            }
        }
    )
    $searchFirst = "search/issues?q=repo%3Aexample%2F$RepositoryName%20is%3Apr%20is%3Aopen%20reviewed-by%3Areviewer%20-author%3Areviewer&per_page=1"
    $searchPage = $searchFirst -replace 'per_page=1$', 'per_page=100'
    $history = @(
        @{
            __typename = 'PullRequestReview'; id = "PRR_$number"
            state = 'DISMISSED'; lastEditedAt = $null
        },
        @{
            __typename = 'ReviewDismissedEvent'; id = "RDE_$number"; createdAt = $dismissed
            previousReviewState = 'APPROVED'
            review = @{ id = "PRR_$number" }
            pullRequestCommit = @{ commit = @{ oid = $Git.head } }
        },
        @{
            __typename = 'PullRequestCommit'; id = "PRC_$number"
            commit = @{ oid = $Git.head; committedDate = $committed }
        }
    )
    $responses = [ordered]@{
        'GET user' = '{"id":42,"login":"reviewer","type":"User"}'
        "GET $prefix" = (@{ id = $repositoryId } | ConvertTo-Json -Compress)
        "GET $searchFirst" = '{"total_count":1,"incomplete_results":false,"items":[]}'
        "GET $searchPage" = (ConvertTo-Json -InputObject @(
            @{ total_count = 1; incomplete_results = $false; items = @(
                @{ number = $number; state = 'open'; draft = $false; title = $Scenario.title }
            ) }
        ) -Compress -Depth 20)
        "GET $prefix/pulls/$number" = ($pull | ConvertTo-Json -Compress -Depth 20)
        "GET $prefix/pulls/$number/reviews?per_page=100" = (ConvertTo-Json `
            -InputObject (, @($reviews)) -Compress -Depth 20)
        "GET $prefix/issues/$number/comments?per_page=100" = (ConvertTo-Json `
            -InputObject (, @($issueComments)) -Compress -Depth 20)
        "GET $prefix/pulls/$number/comments?per_page=100" = (ConvertTo-Json `
            -InputObject (, @($reviewComments)) -Compress -Depth 20)
        "GET $prefix/rules/branches/main?per_page=100" = '[[]]'
        'POST graphql approval-policy' = (@{
            data = @{ repository = @{ pullRequest = @{
                headRefOid = $Git.head; baseRefName = 'main'
                baseRef = @{ name = 'main'; branchProtectionRule = $null }
            } } }
        } | ConvertTo-Json -Compress -Depth 20)
        'POST graphql approval-history' = (@{
            data = @{ repository = @{ pullRequest = @{ timelineItems = @{
                nodes = $history; pageInfo = @{ hasNextPage = $false; endCursor = $null }
            } } } }
        } | ConvertTo-Json -Compress -Depth 20)
        'POST graphql commits' = (@{
            data = @{ repository = @{ pullRequest = @{ commits = @{
                nodes = @(@{ commit = @{ committedDate = $committed } })
                pageInfo = @{ hasNextPage = $false; endCursor = $null }
            } } } }
        } | ConvertTo-Json -Compress -Depth 20)
        'POST graphql approval-commits' = (@{
            data = @{ repository = @{ pullRequest = @{ commits = @{
                nodes = @(@{ commit = @{ oid = $Git.head; committedDate = $committed } })
                pageInfo = @{ hasNextPage = $false; endCursor = $null }
            } } } }
        } | ConvertTo-Json -Compress -Depth 20)
    }
    return ConvertTo-ResponseMap -Responses $responses
}

# Establishes a verified cache miss and preparation identity for a focus session.
function Initialize-FocusSession {
    [CmdletBinding(PositionalBinding = $false)]
    param(
        [Parameter(Mandatory)][string] $Utility,
        [Parameter(Mandatory)][string] $SkillRoot,
        [Parameter(Mandatory)][string] $RecipePath,
        [Parameter(Mandatory)][string] $Session,
        [AllowNull()][string] $Instructions
    )

    $saved = $env:COPILOT_CUSTOM_INSTRUCTIONS_DIRS
    try {
        $env:COPILOT_CUSTOM_INSTRUCTIONS_DIRS = if ($Instructions) { $Instructions } else { '' }
        $snapshotArgs = @(
            'workflow', 'snapshot-instructions', '--session-state', $Session,
            '--skill-root', $SkillRoot
        )
        if ($Instructions) {
            $snapshotArgs += '--user-instructions-only'
        }
        $snapshot = Invoke-StageUtility -Utility $Utility -Arguments $snapshotArgs
        $restoreArgs = @(
            'workflow', 'restore-focus-area-cache', '--session-state', $Session,
            '--input-directory', [string]$snapshot.sourceDirectory,
            '--skill-root', $SkillRoot, '--recipe-path', $RecipePath,
            '--cache-directory', (Join-Path (Split-Path -Parent $Session) 'focus-cache'),
            '--generator-profile', 'gpt-6.1-terra', '--freshness-days', '7'
        )
        $restore = Invoke-StageUtility -Utility $Utility -Arguments $restoreArgs
        if ([string]$restore.status -cne 'Miss' -or
            [string]::IsNullOrWhiteSpace([string]$restore.preparationIdentity)) {
            throw 'Focus-area restore did not confirm a complete cache miss.'
        }
        return $restore
    } finally {
        $env:COPILOT_CUSTOM_INSTRUCTIONS_DIRS = $saved
    }
}

# Publishes deterministic native focus-area artifacts from the selected sections.
function Publish-FocusSession {
    [CmdletBinding(PositionalBinding = $false)]
    param(
        [Parameter(Mandatory)][string] $Utility,
        [Parameter(Mandatory)][string] $Session,
        [Parameter(Mandatory)][System.Collections.IDictionary] $Restore,
        [switch] $Empty
    )

    $generation = Invoke-StageUtility -Utility $Utility -Arguments @(
        'workflow', 'begin-focus-area-generation', '--session-state', $Session,
        '--preparation-identity', [string]$Restore.preparationIdentity
    )
    $null = Invoke-StageUtility -Utility $Utility -Arguments @(
        'workflow', 'index-focus-area-sources', '--session-state', $Session,
        '--generation-id', [string]$generation.generationId
    )
    $index = Read-StageJson -Path (
        Join-Path $generation.preparationState 'instruction-set-source\focus-area-index.json'
    )
    $areas = @()
    $excluded = @()
    if ($Empty) {
        $excluded = @($index.sections | ForEach-Object { [string]$_.id })
    } elseif (@($index.sections).Count -gt 0) {
        $areas = @(
            [ordered]@{
                id = 'scoped-guidance'; title = 'Scoped guidance'
                sectionIds = @($index.sections | ForEach-Object { [string]$_.id })
                sectionOverrides = @()
            }
        )
    }
    Write-StageJson -Path (Join-Path $generation.preparationState 'focus-area-groups.json') -Value @{
        schemaVersion = 1; normativeLinks = @()
        unresolvedNormativeImports = @()
        excludedSectionIds = $excluded; focusAreas = $areas
    }
    $null = Invoke-StageUtility -Utility $Utility -Arguments @(
        'workflow', 'publish-focus-areas', '--session-state', $Session
    )
}

# Verifies that results can reload the one prepared pull-request assessment.
function Get-PreparedEntry {
    [CmdletBinding(PositionalBinding = $false)]
    param(
        [Parameter(Mandatory)][string] $Utility,
        [Parameter(Mandatory)][string] $RunPath,
        [Parameter(Mandatory)][int] $PullRequestId
    )

    $results = Invoke-StageUtility -Utility $Utility -Arguments @(
        'autoreapprove', 'results', '--state-path', $RunPath
    )
    $entry = @($results.items | Where-Object pullRequestId -eq $PullRequestId)
    if ($entry.Count -ne 1) {
        throw "Expected one result for pull request $PullRequestId."
    }
    return $entry[0]
}

# Advances focus-area scenarios to the native pending-synthesis boundary.
function Complete-FocusCoreAssessment {
    [CmdletBinding(PositionalBinding = $false)]
    param(
        [Parameter(Mandatory)][string] $Utility,
        [Parameter(Mandatory)][string] $RunPath,
        [Parameter(Mandatory)][int] $PullRequestId,
        [Parameter(Mandatory)][string] $Output
    )

    $null = Invoke-StageUtility -Utility $Utility -Arguments @(
        'autoreapprove', 'start-worker', '--state-path', $RunPath,
        '--pull-request-id', $PullRequestId
    )
    $assessment = Invoke-StageUtility -Utility $Utility -Arguments @(
        'autoreapprove', 'assessment', '--state-path', $RunPath,
        '--pull-request-id', $PullRequestId, '--compact', '--limit', '100'
    )
    $readToken = [string]$assessment.readToken
    $changeIds = @($assessment.changes | ForEach-Object reference)
    $read = $null
    for ($step = 0; $step -lt 32; $step++) {
        $arguments = @(
            'autoreapprove', 'read-next', '--state-path', $RunPath,
            '--pull-request-id', $PullRequestId, '--read-token', $readToken
        )
        $read = Invoke-StageUtility -Utility $Utility -Arguments $arguments
        if ($read.readToken) {
            $readToken = [string]$read.readToken
        }
        $hasMore = $read.Contains('hasMore') -and $read.hasMore -eq $true
        if (($read.Contains('nextReference') -and $read.nextReference) -or $hasMore) {
            continue
        }
        break
    }
    $current = Invoke-StageUtility -Utility $Utility -Arguments @(
        'autoreapprove', 'assessment', '--state-path', $RunPath,
        '--pull-request-id', $PullRequestId, '--compact', '--limit', '100'
    )
    $conclusionsPath = Join-Path $Output 'core-conclusions.json'
    Write-StageJson -Path $conclusionsPath -Value @{
        stateToken = [string]$current.stateToken
        groups = @(@{
            changes = $changeIds; disposition = 'insignificant'
            rationale = 'The captured core source and discussion evidence is insignificantly scoped.'
            evidence = @(); selfAuthoredExemptions = @()
        })
    }
    $null = Invoke-StageUtility -Utility $Utility -Arguments @(
        'autoreapprove', 'conclude', '--state-path', $RunPath,
        '--pull-request-id', $PullRequestId, '--conclusions-path', $conclusionsPath
    )
    $current = Invoke-StageUtility -Utility $Utility -Arguments @(
        'autoreapprove', 'assessment', '--state-path', $RunPath,
        '--pull-request-id', $PullRequestId, '--compact', '--limit', '100'
    )
    $synthesisPath = Join-Path $Output 'core-synthesis.json'
    Write-StageJson -Path $synthesisPath -Value @{
        stateToken = [string]$current.stateToken; disposition = 'insignificant'
        rationale = 'Core behavior does not independently require approval refusal.'
        discussion = 'The captured discussion is complete.'
        unresolvedConcerns = @(); evidence = @(); selfAuthoredExemptions = @()
    }
    $null = Invoke-StageUtility -Utility $Utility -Arguments @(
        'autoreapprove', 'synthesize', '--state-path', $RunPath,
        '--pull-request-id', $PullRequestId, '--synthesis-path', $synthesisPath
    )
}

$repository = [IO.Path]::GetFullPath((Join-Path $PSScriptRoot '..\..\..'))
$scenarioRoot = Join-Path $repository 'evals\ss-autoreapprove\fixtures\scenarios'
$skillRoot = Join-Path $repository 'skills\ss-autoreapprove'
$focusSkillRoot = Join-Path $repository 'skills\ss-review'
$recipePath = Join-Path $repository 'skills\ss-review\prepare-focus-areas.md'
$utility = (Get-Command ss-ai -CommandType Application -ErrorAction Stop |
    Select-Object -First 1).Source
$realGit = (Get-Command git -CommandType Application -ErrorAction Stop |
    Select-Object -First 1).Source
if ([string]::IsNullOrWhiteSpace($OutputRoot)) {
    $OutputRoot = Join-Path $repository "evals\ss-autoreapprove\fixtures\.eval-cache\$Lane"
}
$OutputRoot = [IO.Path]::GetFullPath($OutputRoot)
$outputLock = Open-RetainedFileLock -Path "$OutputRoot.lock"
try {
    $null = [IO.Directory]::CreateDirectory($OutputRoot)
    $allTaskIds = @(
        'github-self-authored-request',
        'github-unrequested-regression',
        'warm-focus-area-cache-hit'
    )
    if ($TaskId) {
        $unknown = @($TaskId | Where-Object { $_ -notin $allTaskIds })
        if ($unknown.Count -gt 0) {
            throw "Task IDs do not belong to lane '$Lane': $($unknown -join ', ')"
        }
        $allTaskIds = @($TaskId)
    }
    $shimDirectory = Get-StageShimDirectory -Repository $repository
    foreach ($id in $allTaskIds) {
        $output = Join-Path $OutputRoot $id
        Remove-Item -LiteralPath $output -Recurse -Force -ErrorAction SilentlyContinue
        $null = [IO.Directory]::CreateDirectory($output)
        if ($id -ceq 'warm-focus-area-cache-hit') {
            $warmFixture = Join-Path $repository `
                'evals\ss-autoreapprove\fixtures\workflow\warm-focus-area-cache-hit'
            Copy-Item -Path (Join-Path $warmFixture '*') `
                -Destination $output -Recurse -Force

            $cache = Join-Path $output 'focus-area-cache'
            $seedSession = Join-Path $output 'cache-seed'
            $savedInstructions = $env:COPILOT_CUSTOM_INSTRUCTIONS_DIRS
            $useFixtureInstructions = [string]::IsNullOrWhiteSpace($savedInstructions)
            try {
                if ($useFixtureInstructions) {
                    $env:COPILOT_CUSTOM_INSTRUCTIONS_DIRS = Join-Path $output 'instructions'
                }
                $snapshot = Invoke-StageUtility -Utility $utility -Arguments @(
                    'workflow', 'snapshot-instructions',
                    '--session-state', $seedSession,
                    '--skill-root', $focusSkillRoot,
                    '--user-instructions-only'
                )
                $restore = Invoke-StageUtility -Utility $utility -Arguments @(
                    'workflow', 'restore-focus-area-cache',
                    '--session-state', $seedSession,
                    '--input-directory', [string]$snapshot.sourceDirectory,
                    '--skill-root', $focusSkillRoot,
                    '--recipe-path', $recipePath,
                    '--cache-directory', $cache,
                    '--generator-profile', 'gpt-6.1-terra',
                    '--freshness-days', '7'
                )
                if ([string]$restore.status -cne 'Miss') {
                    throw 'The evaluator cache seed did not start from a confirmed miss.'
                }
                $generation = Invoke-StageUtility -Utility $utility -Arguments @(
                    'workflow', 'begin-focus-area-generation',
                    '--session-state', $seedSession,
                    '--preparation-identity', [string]$restore.preparationIdentity
                )
                $null = Invoke-StageUtility -Utility $utility -Arguments @(
                    'workflow', 'index-focus-area-sources',
                    '--session-state', $seedSession,
                    '--generation-id', [string]$generation.generationId
                )
                $index = Read-StageJson -Path (
                    Join-Path $generation.preparationState `
                        'instruction-set-source\focus-area-index.json'
                )
                Write-StageJson -Path (
                    Join-Path $generation.preparationState 'focus-area-groups.json'
                ) -Value @{
                    schemaVersion = 1
                    normativeLinks = @()
                    unresolvedNormativeImports = @()
                    focusAreas = @(@{
                        id = 'review-policy'
                        title = 'Review policy'
                        sectionIds = @($index.sections | ForEach-Object id)
                        sectionOverrides = @()
                    })
                    excludedSectionIds = @()
                }
                $null = Invoke-StageUtility -Utility $utility -Arguments @(
                    'workflow', 'publish-focus-areas',
                    '--session-state', $seedSession
                )
                $null = Invoke-StageUtility -Utility $utility -Arguments @(
                    'workflow', 'save-focus-area-cache',
                    '--session-state', $seedSession
                )
            } finally {
                if ($useFixtureInstructions) {
                    $env:COPILOT_CUSTOM_INSTRUCTIONS_DIRS = $savedInstructions
                }
            }
            $scenarioDirectory = Join-Path $scenarioRoot 'github-self-authored-request'
        } else {
            $scenarioDirectory = Join-Path $scenarioRoot $id
        }
        $scenario = Read-StageJson -Path (Join-Path $scenarioDirectory 'scenario.json')
        $temporaryRoot = Join-Path ([IO.Path]::GetTempPath()) "ss-autoreapprove-stage-$PID-$id"
        Remove-Item -LiteralPath $temporaryRoot -Recurse -Force -ErrorAction SilentlyContinue
        $null = [IO.Directory]::CreateDirectory($temporaryRoot)
        try {
            $git = New-ScenarioRepository -Scenario $scenario -Root $temporaryRoot -RealGit $realGit
            $repositoryName = "autoreapprove-$id".ToLowerInvariant()
            $responseMap = New-GithubResponseMap -RepositoryName $repositoryName `
                -Scenario $scenario -Git $git
            $responsePath = Join-Path $temporaryRoot 'github-responses.json'
            Write-StageJson -Path $responsePath -Value $responseMap
            $savedPath = $env:PATH
            $savedFixtureRepo = $env:SS_AUTOREAPPROVE_E2E_FIXTURE_REPO
            $savedFixtureUrls = $env:SS_AUTOREAPPROVE_E2E_FIXTURE_URLS
            $savedResponses = $env:SS_AUTOREAPPROVE_STAGE_RESPONSES
            $savedRealGit = $env:SS_AUTOREAPPROVE_E2E_REAL_GIT
            try {
                $env:PATH = "$shimDirectory$([IO.Path]::PathSeparator)$savedPath"
                $env:SS_AUTOREAPPROVE_E2E_FIXTURE_REPO = [string]$git.bare
                $repositoryUrl = "https://github.com/example/$repositoryName"
                $env:SS_AUTOREAPPROVE_E2E_FIXTURE_URLS = $repositoryUrl
                $env:SS_AUTOREAPPROVE_STAGE_RESPONSES = $responsePath
                $env:SS_AUTOREAPPROVE_E2E_REAL_GIT = $realGit
                $runPath = Join-Path $output 'run.json'
                Copy-Item -LiteralPath (Join-Path $skillRoot 'significance.md') `
                    -Destination (Join-Path $output 'policy.md')
                $null = Invoke-StageUtility -Utility $utility -Arguments @(
                    'autoreapprove', 'discover', '--repository-url', $repositoryUrl,
                    '--state-path', $runPath, '--policy-path', (Join-Path $output 'policy.md')
                )
                $null = Invoke-StageUtility -Utility $utility -Arguments @(
                    'autoreapprove', 'inspect', '--state-path', $runPath,
                    '--pull-request-id', [int]$scenario.pullRequestId
                )
                if ($id -ceq 'warm-focus-area-cache-hit') {
                    continue
                }
                if ([string]$scenario.platform -ceq 'azureDevOps') {
                    $null = Convert-InspectedRunToAdo `
                        -RunPath $runPath -Scenario $scenario -Git $git
                    $env:SS_AUTOREAPPROVE_E2E_FIXTURE_URLS =
                        "$repositoryUrl,https://dev.azure.com/example/Project/_git/repository"
                }
                if ([string]$scenario.stage -ceq 'incomplete-snapshot') {
                    Copy-Item -LiteralPath (Join-Path $scenarioDirectory 'instructions') `
                        -Destination (Join-Path $output 'instructions') -Recurse
                    continue
                }
                $instructions = if ($scenario.Contains('instructionsDir') -and
                    -not [string]::IsNullOrWhiteSpace([string]$scenario.instructionsDir)) {
                    Join-Path $scenarioDirectory ([string]$scenario.instructionsDir)
                } else {
                    $emptyInstructions = Join-Path $output 'empty-instructions'
                    $null = [IO.Directory]::CreateDirectory($emptyInstructions)
                    [IO.File]::WriteAllText(
                        (Join-Path $emptyInstructions 'operational.instructions.md'),
                        "---`napplyTo: `"`"`n---`n`n# Operational note`n`nNo focus-area source rules apply.`n"
                    )
                    $emptyInstructions
                }
                $focusSession = Join-Path $output 'focus-session'
                $restore = Initialize-FocusSession -Utility $utility -SkillRoot $focusSkillRoot `
                    -RecipePath $recipePath -Session $focusSession -Instructions $instructions
                if ([string]$scenario.stage -ceq 'focus-area') {
                    Publish-FocusSession -Utility $utility -Session $focusSession -Restore $restore
                } else {
                    Publish-FocusSession -Utility $utility -Session $focusSession `
                        -Restore $restore -Empty
                }
                $null = Invoke-StageUtility -Utility $utility -Arguments @(
                    'autoreapprove', 'prepare', '--state-path', $runPath,
                    '--pull-request-id', [int]$scenario.pullRequestId,
                    '--focus-areas-session', $focusSession
                )
                if ([string]$scenario.stage -ceq 'focus-area') {
                    Complete-FocusCoreAssessment -Utility $utility -RunPath $runPath `
                        -PullRequestId ([int]$scenario.pullRequestId) -Output $output
                }
                $null = Get-PreparedEntry -Utility $utility -RunPath $runPath `
                    -PullRequestId ([int]$scenario.pullRequestId)
            } finally {
                $env:PATH = $savedPath
                $env:SS_AUTOREAPPROVE_E2E_FIXTURE_REPO = $savedFixtureRepo
                $env:SS_AUTOREAPPROVE_E2E_FIXTURE_URLS = $savedFixtureUrls
                $env:SS_AUTOREAPPROVE_STAGE_RESPONSES = $savedResponses
                $env:SS_AUTOREAPPROVE_E2E_REAL_GIT = $savedRealGit
            }
        } finally {
            Remove-Item -LiteralPath $temporaryRoot -Recurse -Force -ErrorAction SilentlyContinue
        }
    }
} finally {
    $outputLock.Dispose()
}

Write-Output "Prepared $Lane ss-autoreapprove stage fixtures."
