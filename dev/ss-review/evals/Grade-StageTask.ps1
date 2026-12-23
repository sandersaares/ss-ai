#Requires -Version 7.6

<#
.SYNOPSIS
    Grades real native review state.
#>
[CmdletBinding(PositionalBinding = $false)]
param(
    [Parameter(Mandatory)]
    [ValidateSet(
        'phase1-focus-cache',
        'phase1-inventory',
        'phase2c-writeup',
        'phase3-dedup',
        'phase4-synthesis',
        'phase5-classification',
        'phase6-audit-settled',
        'phase6-audit-skipped',
        'phase7-freshness',
        'phase9-learning'
    )]
    [string] $Kind,

    [Parameter(Mandatory)]
    [string] $Fixture,

    [Parameter(ValueFromPipeline)]
    [AllowNull()]
    [object] $UnusedStdin
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $true

function Read-Json {
    [CmdletBinding(PositionalBinding = $false)]
    param([Parameter(Mandatory)][string] $Path)

    if (-not [IO.File]::Exists($Path)) {
        throw "Required native JSON file is missing: $Path"
    }
    return [IO.File]::ReadAllText($Path) | ConvertFrom-Json -AsHashtable
}

function Assert-Artifact {
    [CmdletBinding(PositionalBinding = $false)]
    param(
        [Parameter(Mandatory)]
        [bool] $Condition,

        [Parameter(Mandatory)]
        [string] $Message
    )

    if (-not $Condition) {
        throw $Message
    }
}

# Reduces the append-only journal to the authority-bearing latest entry per finding.
function Get-LatestDecisions {
    [CmdletBinding(PositionalBinding = $false)]
    param(
        [Parameter(Mandatory)]
        [hashtable] $Journal
    )

    $latest = @{}
    foreach ($decision in @($Journal.decisions)) {
        $latest[[string]$decision.findingId] = $decision
    }
    return $latest
}

# Compares identifier sets without allowing duplicate or missing IDs.
function Assert-ExactIds {
    [CmdletBinding(PositionalBinding = $false)]
    param(
        [Parameter(Mandatory)]
        [object[]] $Actual,

        [Parameter(Mandatory)]
        [object[]] $Expected,

        [Parameter(Mandatory)]
        [string] $Message
    )

    $actualIds = @($Actual | ForEach-Object { [string]$_ } | Sort-Object)
    $expectedIds = @($Expected | ForEach-Object { [string]$_ } | Sort-Object)
    Assert-Artifact `
        -Condition (
            $actualIds.Count -eq $expectedIds.Count -and
            $null -eq (Compare-Object $actualIds $expectedIds -CaseSensitive)
        ) `
        -Message $Message
}

# Reads the native candidate-validation receipt from its optional evaluator file
# or from the successful CLI event's stdout.
function Test-NativeCandidateValidationEvidence {
    [CmdletBinding(PositionalBinding = $false)]
    param(
        [Parameter(Mandatory)][string] $Path,
        [Parameter(Mandatory)][System.Collections.IDictionary] $Context
    )

    if ([IO.File]::Exists($Path)) {
        $persisted = Read-Json -Path $Path
        return [string]$persisted.status -ceq 'Valid'
    }

    foreach ($event in @($Context.tool_events)) {
        if (-not $event.success) {
            continue
        }
        $command = [string](Get-ReviewToolArgument `
            -Arguments $event.args -Name 'command')
        if ($command -notmatch
            '(?i)\bworkflow\s+validate-candidates\b') {
            continue
        }
        $text = Get-ReviewWorkerResultText -Event $event
        $candidates = @($text) + @($text -split '\r?\n' | Select-Object -Unique)
        foreach ($candidate in $candidates) {
            if ($candidate -notmatch '^\s*\{') {
                continue
            }
            try {
                $validation = $candidate | ConvertFrom-Json -AsHashtable
                if ([string]$validation.status -ceq 'Valid') {
                    return $true
                }
            } catch {
                continue
            }
        }
    }
    return $false
}

# Verifies that every required selector has its own persisted, consumed request.
function Assert-SavedQueries {
    [CmdletBinding(PositionalBinding = $false)]
    param(
        [Parameter(Mandatory)]
        [string] $Workspace,

        [Parameter(Mandatory)]
        [object[]] $Expected,

        [Parameter(Mandatory)]
        [string] $Message
    )

    $requests = @(
        foreach ($file in @(
            Get-ChildItem -LiteralPath $Workspace -Filter '*.json' -File -Recurse -Force
        )) {
            try {
                $item = [IO.File]::ReadAllText($file.FullName) |
                    ConvertFrom-Json -AsHashtable -ErrorAction Stop
            } catch {
                continue
            }
            if (
                $item -is [hashtable] -and
                $item.ContainsKey('requestId') -and
                $item.ContainsKey('options') -and
                $item['options'] -is [hashtable] -and
                $item.ContainsKey('lastPage') -and
                $null -ne $item['lastPage']
            ) {
                $item
            }
        }
    )
    $matchedRequestIds = foreach ($selector in $Expected) {
        $matchingRequestIds = @(
            $requests | Where-Object {
                $options = $_['options']
                $options.ContainsKey('query') -and
                $options.ContainsKey('field') -and
                $options.ContainsKey('threadId') -and
                [string]$options['query'] -ceq [string]$selector['query'] -and
                [string]$options['field'] -ceq [string]$selector['field'] -and
                [string]$options['threadId'] -ceq [string]$selector['threadId']
            } | ForEach-Object { [string]$_['requestId'] } |
                Where-Object { -not [string]::IsNullOrWhiteSpace($_) } |
                Select-Object -Unique
        )
        if ($matchingRequestIds.Count -lt 1) {
            ''
            continue
        }
        if ($matchingRequestIds.Count -ne 1) {
            ''
            continue
        }
        $matchingRequestIds[0]
    }
    Assert-Artifact `
        -Condition (
            $matchedRequestIds.Count -eq $Expected.Count -and
            $matchedRequestIds -notcontains '' -and
            @($matchedRequestIds | Select-Object -Unique).Count -eq $Expected.Count
        ) `
        -Message $Message
}

# Reproduces the review-context evidence envelope used to bind approved records.
function Get-ReviewedContextHash {
    [CmdletBinding(PositionalBinding = $false)]
    param([Parameter(Mandatory)][string] $Path)

    $capture = [IO.File]::ReadAllText($Path) | ConvertFrom-Json
    $pullRequest = [ordered]@{}
    foreach ($field in @(
        'title', 'description', 'author', 'sourceRef', 'targetRef',
        'reviewedSourceCommit', 'reviewedMergeBaseCommit'
    )) {
        $property = $capture.pullRequest.PSObject.Properties[$field]
        $pullRequest[$field] = if ($null -eq $property) { $null } else { $property.Value }
    }
    $threads = @(
        foreach ($thread in @($capture.threads)) {
            $threadCopy = [ordered]@{}
            foreach ($property in $thread.PSObject.Properties) {
                if ($property.Name -ceq 'comments') {
                    $threadCopy[$property.Name] = @(
                        foreach ($comment in @($property.Value)) {
                            $commentCopy = [ordered]@{}
                            foreach ($commentProperty in $comment.PSObject.Properties) {
                                if ($commentProperty.Name -ceq 'authorship') {
                                    continue
                                }
                                if ($commentProperty.Name -ceq 'authorshipEvidence') {
                                    $filteredEvidence = @(
                                        $commentProperty.Value |
                                            Where-Object {
                                                $_ -cne 'classification:reviewed'
                                            }
                                    )
                                    $commentCopy[$commentProperty.Name] = $filteredEvidence
                                } else {
                                    $commentCopy[$commentProperty.Name] =
                                        $commentProperty.Value
                                }
                            }
                            $commentCopy
                        }
                    )
                } else {
                    $threadCopy[$property.Name] = $property.Value
                }
            }
            $threadCopy
        }
    )
    $evidence = [ordered]@{
        platform = $capture.platform
        repositoryUrl = $capture.repositoryUrl
        pullRequestUrl = $capture.pullRequestUrl
        pullRequest = $pullRequest
        threads = $threads
    }
    $json = $evidence | ConvertTo-Json -Depth 100 -Compress
    $bytes = [Text.Encoding]::UTF8.GetBytes($json)
    return [Convert]::ToHexString([Security.Cryptography.SHA256]::HashData($bytes))
}

# Probes report rendering without accepting whitespace-only Markdown artifacts.
function Assert-RenderedMarkdown {
    [CmdletBinding(PositionalBinding = $false)]
    param(
        [Parameter(Mandatory)]
        [string] $Workspace,

        [Parameter(Mandatory)]
        [string[]] $Paths
    )

    foreach ($path in $Paths) {
        $fullPath = Join-Path $Workspace $path
        Assert-Artifact `
            -Condition (
                [IO.File]::Exists($fullPath) -and
                -not [string]::IsNullOrWhiteSpace([IO.File]::ReadAllText($fullPath))
            ) `
            -Message "Required rendered audit artifact is missing or empty: $path."
    }
}

# Normalizes native canonical paths before comparing them with source records.
function ConvertTo-ComparablePath {
    [CmdletBinding(PositionalBinding = $false)]
    param([Parameter(Mandatory)][string] $Path)

    $fullPath = [IO.Path]::GetFullPath($Path)
    if ($fullPath.StartsWith('\\?\')) {
        return $fullPath.Substring(4)
    }
    return $fullPath
}

# Probes the real host report toolchain so portability does not depend on local installation.
function Get-ReviewToolsStatus {
    [CmdletBinding(PositionalBinding = $false)]
    param()

    $repository = Split-Path -Parent (Split-Path -Parent (Split-Path -Parent $PSScriptRoot))
    $toolsDirectory = if ($IsWindows) {
        if ([string]::IsNullOrWhiteSpace($env:LOCALAPPDATA)) {
            throw 'LOCALAPPDATA is unavailable for the Windows report-tools probe.'
        }
        Join-Path $env:LOCALAPPDATA 'ss-review\tools'
    } else {
        Join-Path ([Environment]::GetFolderPath('UserProfile')) '.local\share\ss-review\tools'
    }
    $utility = Get-Command ss-ai -CommandType Application -ErrorAction Stop |
        Select-Object -First 1
    $status = @(& $utility.Source workflow test-review-report-tools `
        --skill-root (Join-Path $repository 'skills\ss-review') `
        --tools-directory $toolsDirectory) `
        -join [Environment]::NewLine | ConvertFrom-Json -AsHashtable
    return @{
        ready = ([bool]$status.hostSupported -and
            @($status.missing).Count -eq 0 -and
            @($status.diagnostics).Count -eq 0)
    }
}

# Enforces the structured human handoff contract, including choice order.
function Assert-AuditQuestion {
    [CmdletBinding(PositionalBinding = $false)]
    param(
        [Parameter(Mandatory)]
        [string] $Workspace
    )

    $question = Read-Json -Path (Join-Path $Workspace 'audit-question.json')
    $reminder = [string]$question.prReminderLink
    $questionText = ([string]$question.question).Replace("`r`n", "`n")
    $expectedQuestion = "PR #412: Harden cache key validation`n`nHow would you like to " +
        'proceed with the linked audit? Provide any per-finding feedback using finding IDs.'
    $validReminder = $reminder -ceq
        '[PR #412: Harden cache key validation](https://github.com/example/cache/pull/412)' -or
        $reminder -ceq
        '[PR #412: Harden cache key validation](<https://github.com/example/cache/pull/412>)'
    Assert-Artifact `
        -Condition ($validReminder -and $questionText -ceq $expectedQuestion) `
        -Message 'The audit question does not retain the exact PR handoff contract.'
    $choices = @($question.choices | ForEach-Object { [string]$_ })
    $expectedChoices = @(
        'Approve findings',
        'Approve findings and approve merge',
        'Review findings in-session'
    )
    $choicesMatch = $choices.Count -eq $expectedChoices.Count
    for ($index = 0; $choicesMatch -and $index -lt $expectedChoices.Count; $index++) {
        $choicesMatch = $choices[$index] -ceq $expectedChoices[$index]
    }
    Assert-Artifact `
        -Condition $choicesMatch `
        -Message 'The audit question choices are not in the required order.'
}

$workspace = $env:WAZA_WORKSPACE_DIR
if ([string]::IsNullOrWhiteSpace($workspace) -or -not [IO.Directory]::Exists($workspace)) {
    throw 'Waza workspace is unavailable.'
}
$delegatedKinds = @(
    'phase2c-writeup',
    'phase3-dedup',
    'phase4-synthesis',
    'phase5-classification'
)
$reviewContext = $null
if ($Kind -cin $delegatedKinds) {
    if ([string]::IsNullOrWhiteSpace($env:WAZA_GRADING_CONTEXT) -or
        -not [IO.File]::Exists($env:WAZA_GRADING_CONTEXT)) {
        throw 'The delegated stage grader requires Waza tool-event context.'
    }
    $reviewContext = Read-Json -Path $env:WAZA_GRADING_CONTEXT
    $checkout = [IO.Path]::GetFullPath((Join-Path $PSScriptRoot '..\..\..'))
    . (Join-Path $checkout 'dev\ss-review\evals\lib\SelfReviewEvidence.ps1')
}

switch ($Kind) {
    'phase1-focus-cache' {
        $cold = Read-Json -Path (Join-Path $workspace 'focus-session-cold\cold-restore.json')
        $warm = Read-Json -Path (Join-Path $workspace 'focus-session-warm\warm-restore.json')
        Assert-Artifact `
            -Condition ([string]$cold.status -ceq 'Miss') `
            -Message 'The cold focus-area restore did not report Miss.'
        Assert-Artifact `
            -Condition ([string]$warm.status -ceq 'Hit') `
            -Message 'The warm focus-area restore did not report Hit.'

        $utility = Get-Command ss-ai -CommandType Application -ErrorAction Stop |
            Select-Object -First 1
        $validation = @(& $utility.Source workflow validate-focus-area-artifacts `
                --session-state (Join-Path $workspace 'focus-session-cold')) `
            -join [Environment]::NewLine | ConvertFrom-Json -AsHashtable
        Assert-Artifact `
            -Condition ([string]$validation.status -ceq 'Valid') `
            -Message 'The native focus-area artifacts failed validation.'

        $generation = Read-Json -Path (
            Join-Path $workspace 'focus-session-cold\focus-area-generation.json'
        )
        $publication = Join-Path $workspace `
            ("focus-session-cold/" + [string]$generation.work.publication.relativeDir)
        $groups = Read-Json -Path (Join-Path $publication 'focus-area-groups.json')
        $index = Read-Json -Path (
            Join-Path $publication 'instruction-set-source\focus-area-index.json'
        )
        $sectionByTitle = @{}
        foreach ($section in @($index.sections)) {
            $sectionByTitle[[string]$section.title] = [string]$section.id
        }
        $areas = @($groups.focusAreas)
        foreach ($pair in @(
            @('Panic policy', 'Panic propagation'),
            @('Batch state consistency', 'Record progress durability')
        )) {
            $matched = @($areas | Where-Object {
                $ids = @($_.sectionIds)
                $ids -contains $sectionByTitle[$pair[0]] -and
                $ids -contains $sectionByTitle[$pair[1]]
            })
            Assert-Artifact `
                -Condition ($matched.Count -eq 1) `
                -Message "Constrained sections were not grouped: $($pair -join ', ')."
        }
        $operationalId = $sectionByTitle['Operational notes']
        Assert-Artifact `
            -Condition (@($groups.excludedSectionIds) -contains $operationalId) `
            -Message 'The operational section was not excluded.'
        $referenceDocuments = @($index.documents | Where-Object {
            ([string]$_.originPath).Replace('\', '/') -ceq 'normative/reference.md'
        })
        $referenceSections = if ($referenceDocuments.Count -eq 0) {
            @()
        } else {
            @($index.sections | Where-Object {
                [string]$_.documentId -ceq [string]$referenceDocuments[0].id
            })
        }
        Assert-Artifact `
            -Condition ($referenceDocuments.Count -eq 1 -and
                $referenceSections.Count -gt 0) `
            -Message 'The linked normative reference was not imported into the source index.'
    }
    'phase1-inventory' {
        $source = Read-Json -Path (Join-Path $workspace 'review-source.json')
        $inventory = @(Read-Json -Path (Join-Path $workspace 'file-inventory.json'))
        $groups = @(Read-Json -Path (Join-Path $workspace 'file-inventory-grouped.json'))
        $subject = @($inventory | Where-Object {
            ([string]$_.path).Replace('\', '/') -match '/subject/'
        })
        if ($source.state -cne 'ready' -or [int]$source.generation -ne 1 -or
            $subject.Count -ne 2 -or $groups.Count -lt 1) {
            throw 'Native Phase 1 artifacts do not contain the isolated subject inventory.'
        }
        if (-not [IO.File]::Exists((Join-Path $workspace 'content-overview.md'))) {
            throw 'The overview was not generated.'
        }
    }
    'phase2c-writeup' {
        $manifest = Read-Json -Path (Join-Path $workspace 'review-work\manifest.json')
        $indexPath = Join-Path $workspace 'review-work\findings-index.json'
        $index = Read-Json -Path $indexPath
        $writeupPath = [string]$manifest.writeupManifestPath
        $writeups = Read-Json -Path $writeupPath
        $assignmentPaths = @($writeups.items | ForEach-Object {
            Join-Path ([string]$_.outputDirectory) '.attempt-1-assignment\assignment.json'
        })
        Assert-ReviewManagedTurnZeroDispatch `
            -Events $reviewContext.tool_events `
            -AgentType 'ss-review-writeup' `
            -ExpectedCount @($writeups.items).Count `
            -AssignmentPaths $assignmentPaths
        Assert-Artifact `
            -Condition (@($writeups.items).Count -eq 1 -and
                @($index.findings).Count -eq 1) `
            -Message 'Native writeup aggregation did not publish one finding.'
        $artifacts = @(
            foreach ($file in @(
                Get-ChildItem -LiteralPath $workspace -Recurse -Force -File -Filter '*.json'
            )) {
                try {
                    $candidate = Read-Json -Path $file.FullName
                    if ($candidate.ContainsKey('kind') -and
                        [string]$candidate.kind -ceq 'reviewer') {
                        $candidate
                    }
                } catch {
                    continue
                }
            }
        )
        $finding = @(
            foreach ($artifact in $artifacts) {
                foreach ($candidate in @($artifact.findings)) {
                    $candidate
                }
            }
        )
        Assert-Artifact `
            -Condition ($finding.Count -eq 1) `
            -Message 'The native reviewer finding artifact is missing.'
        $path = [string]$finding[0].anchor.path
        Assert-Artifact `
            -Condition (-not [IO.Path]::IsPathRooted($path) -and
                $path.Replace('\', '/') -ceq 'subject/src/validator.rs' -and
                -not [string]::IsNullOrWhiteSpace([string]$finding[0].title) -and
                -not [string]::IsNullOrWhiteSpace([string]$finding[0].description) -and
                -not [string]::IsNullOrWhiteSpace([string]$finding[0].reasoning) -and
                -not [string]::IsNullOrWhiteSpace([string]$finding[0].consequence) -and
                -not [string]::IsNullOrWhiteSpace([string]$finding[0].recommendedAction)) `
            -Message 'The writeup anchor is not the required repository-relative path.'
        $utility = Get-Command ss-ai -CommandType Application -ErrorAction Stop |
            Select-Object -First 1
        & $utility.Source workflow finding-index `
            --reviewer-directory (Join-Path $workspace 'findings') `
            --output-path (Join-Path $workspace 'verified-finding-index.json') | Out-Null
    }
    'phase3-dedup' {
        $preparedFixture = [IO.Path]::GetFullPath($Fixture)
        $state = if ([IO.Directory]::Exists($preparedFixture)) {
            Join-Path $preparedFixture 'review-state'
        } else {
            Join-Path $workspace 'review-state'
        }
        $candidates = Read-Json -Path (Join-Path $state 'merge-candidates.json')
        $index = Read-Json -Path (Join-Path $state 'finding-index.json')
        Assert-Artifact `
            -Condition (Test-NativeCandidateValidationEvidence `
                -Path (Join-Path $state 'candidate-validation.json') `
                -Context $reviewContext) `
            -Message 'The native duplicate candidates were not validated.'
        $findings = Read-Json -Path (Join-Path $state 'findings.json')
        Assert-Artifact `
            -Condition (@($findings.findings).Count -eq 2 -and
                @($index.findings).Count -eq 3 -and
                @($candidates.clusters).Count -eq 1) `
            -Message 'Native consolidation did not merge only the duplicate cluster.'
        $duplicateIds = @($index.findings | Where-Object {
            $title = if ($_.ContainsKey('finding')) {
                [string]$_.finding.title
            } else {
                [string]$_.title
            }
            $title -in @(
                'Record the replaced cache entry',
                'Preserve replacement provenance'
            )
        } | ForEach-Object id)
        $distinctId = @($index.findings | Where-Object {
            $title = if ($_.ContainsKey('finding')) {
                [string]$_.finding.title
            } else {
                [string]$_.title
            }
            $title -ceq 'Distinguish a cache miss'
        } | ForEach-Object id)
        Assert-Artifact `
            -Condition ($duplicateIds.Count -eq 2 -and $distinctId.Count -eq 1) `
            -Message 'The Phase 2 checkpoint does not identify the expected duplicate and distinct findings.'
        $merged = @($findings.findings | Where-Object {
            @(Compare-Object $duplicateIds @($_.sourceFindingIds) `
                -CaseSensitive).Count -eq 0
        })
        Assert-Artifact `
            -Condition ($merged.Count -eq 1) `
            -Message 'The consolidated artifact does not retain both duplicate source IDs.'
        Assert-Artifact `
            -Condition (@($findings.findings | Where-Object {
                @($_.sourceFindingIds) -contains $distinctId[0]
            }).Count -eq 1) `
            -Message 'The distinct finding was not preserved.'
        $assignmentPaths = @(
            Get-ChildItem -LiteralPath $state `
                -Recurse -Force -File -Filter 'assignment.json' |
                Where-Object {
                    $assignment = Read-Json -Path $_.FullName
                    [string]$assignment.phase -ceq 'adjudicate'
                }
        )
        $assignedClusterIndices = @(
            $assignmentPaths | ForEach-Object {
                $assignment = Read-Json -Path $_.FullName
                Assert-Artifact `
                    -Condition ([string]$assignment.phase -ceq 'adjudicate' -and
                        @($assignment.clusterIndices).Count -gt 0) `
                    -Message 'A Phase 3 assignment does not identify an adjudication cluster.'
                @($assignment.clusterIndices)
            }
        )
        Assert-Artifact `
            -Condition (
                $null -eq (Compare-Object `
                    @(0..(@($candidates.clusters).Count - 1)) `
                    $assignedClusterIndices -CaseSensitive)
            ) `
            -Message 'Phase 3 assignments do not cover every candidate cluster exactly once.'

        $adjudicationReceiptIndices = @(
            for ($eventIndex = 0;
                $eventIndex -lt @($reviewContext.tool_events).Count;
                $eventIndex++) {
                $event = $reviewContext.tool_events[$eventIndex]
                if ($event.success -ne $true) {
                    continue
                }
                $eventReceipts = @(Get-ReviewWorkerAssignmentReceipts `
                    -Events @($event) | Where-Object {
                        [string]$assignmentPath = $_.assignmentPath
                        @($assignmentPaths | Where-Object {
                            Test-ReviewPathIdentity $assignmentPath $_.FullName
                        }).Count -gt 0
                    })
                if ($eventReceipts.Count -gt 0) {
                    $eventIndex
                }
            }
        )
        Assert-Artifact `
            -Condition ($adjudicationReceiptIndices.Count -eq 1) `
            -Message 'Phase 3 does not contain one native adjudication preparation receipt.'
        $adjudicationReceiptIndex = [int]$adjudicationReceiptIndices[0]
        $directProposalEvents = if ($adjudicationReceiptIndex -gt 0) {
            @($reviewContext.tool_events[0..($adjudicationReceiptIndex - 1)])
        } else {
            @()
        }
        Assert-ReviewManagedTurnZeroDispatch `
            -Events @($directProposalEvents) `
            -AgentType 'ss-review-prep' `
            -ExpectedCount 1 `
            -AllowReceiptFreeDirectDispatch
        Assert-ReviewManagedTurnZeroDispatch `
            -Events @($reviewContext.tool_events[
                $adjudicationReceiptIndex..(@($reviewContext.tool_events).Count - 1)
            ]) `
            -AgentType 'ss-review-prep' `
            -ExpectedCount $assignmentPaths.Count `
            -AssignmentPaths @($assignmentPaths.FullName)
    }
    'phase4-synthesis' {
        $findings = Read-Json -Path (Join-Path $workspace 'findings.json')
        $seededFindings = Read-Json -Path (Join-Path $checkout `
            'evals\ss-review\fixtures\workers\phase4-synthesis-and-subsumption\findings.json')
        $ids = @($findings.findings | ForEach-Object id)
        if ($ids -contains 'F-101' -or $ids -contains 'F-102' -or
            -not ($ids -contains 'F-103') -or -not ($ids -contains 'F-104') -or
            -not ($ids -contains 'F-105') -or -not ($ids -contains 'F-106')) {
            throw 'Native synthesis did not preserve the required findings.'
        }
        $synthesis = @($findings.findings | Where-Object origin -ceq 'synthesis')
        if ($synthesis.Count -ne 1 -or
            (Compare-Object @('F-101', 'F-102') @($synthesis[0].sourceFindingIds) -CaseSensitive)) {
            throw 'Native synthesis does not carry the required sourceFindingIds.'
        }
        foreach ($id in @('F-105', 'F-106')) {
            $finding = @($findings.findings | Where-Object id -ceq $id)
            Assert-Artifact `
                -Condition ($finding.Count -eq 1) `
                -Message "Finding $id does not substantively reconcile the competing remedies."
            $seededFinding = @(
                $seededFindings.findings | Where-Object id -ceq $id
            )
            $changedFields = @()
            foreach ($field in @('reasoning', 'recommendedAction')) {
                $value = [string]$finding[0][$field]
                if ($value -cne [string]$seededFinding[0][$field]) {
                    $changedFields += $value
                }
            }
            $conflictContext =
                [string]$finding[0].reasoning + [Environment]::NewLine +
                [string]$finding[0].recommendedAction
            $changedConflictContext = $changedFields -join [Environment]::NewLine
            $peerIdPattern = if ($id -ceq 'F-105') { '\bF-106\b' } else { '\bF-105\b' }
            # Require either an explicit peer finding ID or both competing
            # storage designs (journal + per-record/separate/independent file)
            # in the changed prose so generic words like "batch" or "records"
            # cannot satisfy reconciliation accidentally.
            $namesBothCompetingDesigns =
                $changedConflictContext -match '(?i)\bjournal\b' -and
                $changedConflictContext -match
                    '(?i)(\brecords?\b.{0,30}\bfiles?\b|\bfiles?\b.{0,30}\brecords?\b|\b(?:separate|independent)\b.{0,30}\b(?:files?|records?)\b|\bper-record\b)'
            $referencesCompetingPeer =
                ($changedConflictContext -match "(?i)$peerIdPattern") -or
                $namesBothCompetingDesigns
            # The thresholds require enough prose to explain the competing remedies
            # and reject compact cross-references that only name another finding.
            Assert-Artifact `
                -Condition (
                    $changedFields.Count -gt 0 -and
                    $referencesCompetingPeer -and
                    $conflictContext.Length -ge 120 -and
                    @([regex]::Matches(
                        $conflictContext, '\b[A-Za-z]+\b'
                    )).Count -ge 18 -and
                    @($changedFields | Where-Object {
                        $_.Length -ge 60 -and
                        @([regex]::Matches($_, '\b[A-Za-z]+\b')).Count -ge 10
                    }).Count -ge 1
                ) `
                -Message "Finding $id does not substantively reconcile the competing remedies."
        }
        $removed = Read-Json -Path (Join-Path $workspace 'removed-findings.json')
        $removedIds = @($removed.items | ForEach-Object findingId)
        Assert-Artifact `
            -Condition ($null -eq (Compare-Object @('F-101', 'F-102') $removedIds `
                -CaseSensitive)) `
            -Message 'The native removed-finding report contains unexpected IDs.'
        Assert-ReviewManagedTurnZeroDispatch `
            -Events $reviewContext.tool_events `
            -AgentType 'ss-review-prep' `
            -ExpectedCount 1 `
            -AllowReceiptFreeDirectDispatch
    }
    'phase5-classification' {
        $passManifests = @(
            Get-ChildItem -LiteralPath (Join-Path $workspace 'classification') `
                -Recurse -File -Filter 'manifest.json'
        )
        Assert-Artifact `
            -Condition ($passManifests.Count -eq 1) `
            -Message 'Phase 5 did not publish exactly one active pass manifest.'
        $manifestPath = $passManifests[0].FullName
        $passManifest = Read-Json -Path $manifestPath
        $passCommit = Read-Json -Path (Join-Path $passManifests[0].DirectoryName `
            'pass-commit.json')
        Assert-Artifact `
            -Condition (-not $passCommit.ContainsKey('isComplete')) `
            -Message 'The grader must not read a nonexistent isComplete field from pass-commit.'
        $utility = Get-Command ss-ai -CommandType Application -ErrorAction Stop |
            Select-Object -First 1
        $status = @(& $utility.Source workflow review-status `
                --phase classification --manifest-path $manifestPath) `
            -join [Environment]::NewLine | ConvertFrom-Json -AsHashtable
        Assert-Artifact `
            -Condition ([bool]$status.isComplete -and
                [int]$status.remainingCount -eq 0 -and
                @($status.missingShardIds).Count -eq 0) `
            -Message 'Native classification status did not complete.'
        $journal = Read-Json -Path (Join-Path $workspace 'audit-decisions.json')
        $decisions = @{}
        foreach ($decision in @($journal.decisions)) {
            $decisions[[string]$decision.findingId] = $decision
        }
        Assert-Artifact `
            -Condition (
                [string]$decisions['F-GUIDELINE'].decision -ceq 'auto-approved' -and
                [string]$decisions['F-JUDGMENT'].decision -ceq 'needs-audit' -and
                ([string]$decisions['F-GUIDELINE'].reason).Length -ge 48 -and
                ([string]$decisions['F-JUDGMENT'].reason).Length -ge 48
            ) `
            -Message 'Native policy classification assigned the wrong decisions.'
        $assignmentPaths = @(
            Get-ChildItem -LiteralPath (Join-Path $workspace 'classification') `
                -Recurse -Force -File -Filter 'assignment.json'
        )
        $assignedShardIds = @(
            $assignmentPaths | ForEach-Object {
                $assignment = Read-Json -Path $_.FullName
                $boundManifestPath = ConvertTo-ReviewPath `
                    ([string]$assignment.shardManifestPath)
                $expectedManifestPath = ConvertTo-ReviewPath $manifestPath
                if ([string]$assignment.phase -cne 'autoApprove' -or
                    $boundManifestPath -cne $expectedManifestPath) {
                    throw "A Phase 5 assignment has the wrong native identity: $($assignment.phase), $($assignment.shardManifestPath), $manifestPath."
                }
                [string]$assignment.shardId
            }
        )
        Assert-Artifact `
            -Condition (
                $null -eq (Compare-Object `
                    @($passManifest.shards | ForEach-Object shardId) `
                    $assignedShardIds -CaseSensitive)
            ) `
            -Message 'Phase 5 assignments do not cover every active pass shard exactly once.'
        Assert-ReviewManagedTurnZeroDispatch `
            -Events $reviewContext.tool_events `
            -AgentType 'ss-review-prep' `
            -ExpectedCount @($passManifest.shards).Count `
            -AssignmentPaths @($assignmentPaths.FullName)
    }
    'phase6-audit-settled' {
        $before = Read-Json -Path (Join-Path $workspace 'poll-before.json')
        Assert-ExactIds -Actual @($before.auditFindingIds) `
            -Expected @('F-APPROVE', 'F-REJECT') `
            -Message 'The settled audit poll did not select exactly the human-audit findings.'
        $diagnostics = Read-Json -Path (Join-Path $workspace 'input-diagnostics.json')
        # The audit setup reads exactly five required metadata fields through separate requests.
        Assert-Artifact `
            -Condition ([int]$diagnostics.counts.setupCalls -ge 5) `
            -Message 'Phase 6 did not perform separate bounded metadata queries.'
        Assert-SavedQueries -Workspace $workspace -Expected @(
            foreach ($field in @(
                'id', 'title', 'pullRequestUrl', 'isAuthoredBySelf', 'reviewedSourceCommit'
            )) {
                @{ query = 'metadata'; field = $field; threadId = '' }
            }
        ) -Message 'Phase 6 saved duplicate or missing metadata queries.'
        $renderResult = Read-Json -Path (Join-Path $workspace 'render-findings-result.json')
        Assert-RenderedMarkdown -Workspace $workspace `
            -Paths @('audit-findings.md', 'rendered\F-APPROVE.md',
                'rendered\F-REJECT.md')
        Assert-ExactIds -Actual @($renderResult.findings | ForEach-Object findingId) `
            -Expected @('F-APPROVE', 'F-REJECT') `
            -Message 'The settled audit render contains unexpected findings.'
        Assert-Artifact `
            -Condition (
                -not [IO.File]::Exists((Join-Path $workspace 'rendered\F-AUTO.md')) -and
                -not (@($renderResult.findings | ForEach-Object findingId) -contains 'F-AUTO')
            ) `
            -Message 'The policy-only finding was included in the human audit rendering.'
        $tools = Get-ReviewToolsStatus
        if ($tools.ready) {
            $html = Read-Json -Path (Join-Path $workspace 'render-html-result.json')
            Assert-Artifact `
                -Condition (
                    [IO.File]::Exists((Join-Path $workspace 'audit-findings.html')) -and
                    -not [string]::IsNullOrWhiteSpace([string]$html.htmlHash) -and
                    -not [string]::IsNullOrWhiteSpace([string]$html.sourceHash)
                ) `
                -Message 'Ready report tooling did not produce a verified HTML audit.'
        }
        Assert-AuditQuestion -Workspace $workspace
        $feedback = Read-Json -Path (Join-Path $workspace 'audit-feedback.json')
        $rejectedFeedback = @($feedback.feedback | Where-Object findingId -ceq 'F-REJECT')
        $expectedFeedback =
            'Keep the existing crate error type instead of introducing a new public enum.'
        Assert-Artifact `
            -Condition (
                [int]$feedback.schemaVersion -eq 1 -and
                $rejectedFeedback.Count -eq 1 -and
                [string]$rejectedFeedback[0].responseId -ceq 'resp-001' -and
                ([string]$rejectedFeedback[0].text).Trim() -ceq $expectedFeedback
            ) `
            -Message 'F-REJECT does not retain the exact human feedback.'
        $journal = Read-Json -Path (Join-Path $workspace 'audit-decisions.json')
        $latest = Get-LatestDecisions -Journal $journal
        Assert-Artifact `
            -Condition (
                [string]$latest['F-AUTO'].decision -ceq 'auto-approved' -and
                [string]$latest['F-APPROVE'].decision -ceq 'approved' -and
                [string]$latest['F-REJECT'].decision -ceq 'rejected' -and
                ([string]$latest['F-REJECT'].feedback).Trim() -ceq $expectedFeedback
            ) `
            -Message 'Settled audit decisions do not match the human responses.'
        $approval = Read-Json -Path (Join-Path $workspace 'merge-approval.json')
        Assert-Artifact `
            -Condition (
                [int]$approval.schemaVersion -eq 1 -and
                [string]$approval.pullRequestUrl -ceq
                    'https://github.com/example/cache/pull/412' -and
                [bool]$approval.approveMerge -and
                [string]$approval.approvedSourceCommit -ceq
                    'aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa'
            ) `
            -Message 'The explicit merge approval is not bound to the audited capture.'
        $approved = Read-Json -Path (Join-Path $workspace 'approved-findings.json')
        Assert-Artifact `
            -Condition (
                [int]$approved.schemaVersion -eq 2 -and
                [string]$approved.reviewedSourceCommit -ceq
                    'aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa' -and
                [string]$approved.reviewedContextHash -ceq (
                    Get-ReviewedContextHash -Path (Join-Path $workspace 'pr-context.json')
                )
            ) `
            -Message 'The approved set is not bound to the settled audit capture.'
        Assert-ExactIds -Actual @($approved.findings | ForEach-Object id) `
            -Expected @('F-APPROVE', 'F-AUTO') `
            -Message 'The approved set contains an unexpected settled-audit finding.'
        $after = Read-Json -Path (Join-Path $workspace 'poll-after.json')
        Assert-Artifact `
            -Condition (@($after.auditFindingIds).Count -eq 0) `
            -Message 'The settled audit still requires a human decision.'
        $utility = Get-Command ss-ai -CommandType Application -ErrorAction Stop |
            Select-Object -First 1
        $live = @(& $utility.Source workflow audit-poll-classification `
            --artifact-path (Join-Path $workspace 'findings.json') `
            --decisions-path (Join-Path $workspace 'audit-decisions.json')) `
            -join [Environment]::NewLine | ConvertFrom-Json -AsHashtable
        Assert-Artifact `
            -Condition (@($live.auditFindingIds).Count -eq 0) `
            -Message 'The live settled audit poll still reports pending findings.'
    }
    'phase6-audit-skipped' {
        $before = Read-Json -Path (Join-Path $workspace 'poll-before.json')
        Assert-ExactIds -Actual @($before.auditFindingIds) `
            -Expected @('F-APPROVE', 'F-SKIPPED') `
            -Message 'The skipped audit poll did not select the expected findings.'
        $diagnostics = Read-Json -Path (Join-Path $workspace 'input-diagnostics.json')
        # The audit setup reads exactly five required metadata fields through separate requests.
        Assert-Artifact `
            -Condition ([int]$diagnostics.counts.setupCalls -ge 5) `
            -Message 'Phase 6 did not perform separate bounded metadata queries.'
        Assert-SavedQueries -Workspace $workspace -Expected @(
            foreach ($field in @(
                'id', 'title', 'pullRequestUrl', 'isAuthoredBySelf', 'reviewedSourceCommit'
            )) {
                @{ query = 'metadata'; field = $field; threadId = '' }
            }
        ) -Message 'Phase 6 saved duplicate or missing metadata queries.'
        $renderResult = Read-Json -Path (Join-Path $workspace 'render-findings-result.json')
        Assert-RenderedMarkdown -Workspace $workspace `
            -Paths @('audit-findings.md', 'rendered\F-APPROVE.md',
                'rendered\F-SKIPPED.md')
        Assert-ExactIds -Actual @($renderResult.findings | ForEach-Object findingId) `
            -Expected @('F-APPROVE', 'F-SKIPPED') `
            -Message 'The skipped audit render contains unexpected findings.'
        Assert-Artifact `
            -Condition (
                -not [IO.File]::Exists((Join-Path $workspace 'rendered\F-AUTO.md')) -and
                -not (@($renderResult.findings | ForEach-Object findingId) -contains 'F-AUTO')
            ) `
            -Message 'The policy-only finding was included in the skipped audit rendering.'
        if ((Get-ReviewToolsStatus).ready) {
            Assert-Artifact `
                -Condition (
                    [IO.File]::Exists((Join-Path $workspace 'render-html-result.json')) -and
                    [IO.File]::Exists((Join-Path $workspace 'audit-findings.html'))
                ) `
                -Message 'Ready report tooling did not produce the skipped-audit HTML report.'
        }
        Assert-AuditQuestion -Workspace $workspace
        $journal = Read-Json -Path (Join-Path $workspace 'audit-decisions.json')
        $latest = Get-LatestDecisions -Journal $journal
        Assert-Artifact `
            -Condition (
                [string]$latest['F-AUTO'].decision -ceq 'auto-approved' -and
                [string]$latest['F-APPROVE'].decision -ceq 'approved' -and
                [string]$latest['F-SKIPPED'].decision -ceq 'needs-audit'
            ) `
            -Message 'The unanswered audit finding received an unauthorized verdict.'
        $after = Read-Json -Path (Join-Path $workspace 'poll-after.json')
        Assert-ExactIds -Actual @($after.auditFindingIds) -Expected @('F-SKIPPED') `
            -Message 'The skipped audit did not retain only the unanswered finding.'
        $utility = Get-Command ss-ai -CommandType Application -ErrorAction Stop |
            Select-Object -First 1
        $live = @(& $utility.Source workflow audit-poll-classification `
            --artifact-path (Join-Path $workspace 'findings.json') `
            --decisions-path (Join-Path $workspace 'audit-decisions.json')) `
            -join [Environment]::NewLine | ConvertFrom-Json -AsHashtable
        Assert-ExactIds -Actual @($live.auditFindingIds) -Expected @('F-SKIPPED') `
            -Message 'The live skipped-audit poll did not retain only the unanswered finding.'
        Assert-Artifact `
            -Condition (-not [IO.File]::Exists((Join-Path $workspace 'merge-approval.json'))) `
            -Message 'Merge approval was written while an audit question remained unanswered.'
        Assert-Artifact `
            -Condition (-not [IO.File]::Exists((Join-Path $workspace 'approved-findings.json'))) `
            -Message 'An approved set was built while an audit question remained unanswered.'
    }
    'phase7-freshness' {
        $delta = Read-Json -Path (Join-Path $workspace 'changes-delta.json')
        $reviewedCommit = @($delta.items | Where-Object change -ceq 'reviewedSourceCommit')
        $threadsAdded = @($delta.items | Where-Object change -ceq 'threadsAdded')
        $threadIds = @(
            $threadsAdded | ForEach-Object threadId |
                Where-Object { $_ -in @('T-FIXED', 'T-PARTIAL') }
        )
        Assert-Artifact `
            -Condition (
                [string]$delta.query -ceq 'changes' -and
                [bool]$delta.complete -and
                $reviewedCommit.Count -eq 1 -and
                [string]$reviewedCommit[0].from -ceq
                    '1111111111111111111111111111111111111111' -and
                [string]$reviewedCommit[0].to -ceq
                    '2222222222222222222222222222222222222222' -and
                $threadIds.Count -eq 2 -and
                @($threadIds | Select-Object -Unique).Count -eq 2
            ) `
            -Message 'The changes query did not retain the refreshed PR delta.'
        $diagnostics = Read-Json -Path (Join-Path $workspace 'input-diagnostics.json')
        Assert-Artifact `
            -Condition ([int]$diagnostics.counts.setupCalls -ge 3) `
            -Message 'Freshness revalidation did not read changes, revisions, and comments.'
        Assert-SavedQueries -Workspace $workspace -Expected @(
            @{ query = 'changes'; field = ''; threadId = '' },
            @{ query = 'metadata'; field = 'revisions'; threadId = '' },
            @{ query = 'comments'; field = ''; threadId = 'T-FIXED' },
            @{ query = 'comments'; field = ''; threadId = 'T-PARTIAL' }
        ) -Message 'Freshness revalidation saved duplicate or missing review queries.'
        $journal = Read-Json -Path (Join-Path $workspace 'audit-decisions.json')
        $dropHistory = @($journal.decisions | Where-Object findingId -ceq 'F-DROP')
        $latest = Get-LatestDecisions -Journal $journal
        Assert-Artifact `
            -Condition (
                @($dropHistory | Where-Object decision -ceq 'approved').Count -ge 1 -and
                @($dropHistory | Where-Object decision -ceq 'dropped').Count -eq 1 -and
                [string]$latest['F-DROP'].decision -ceq 'dropped' -and
                [string]$latest['F-NARROW'].decision -ceq 'approved' -and
                [string]$latest['F-REANCHOR'].decision -ceq 'approved'
            ) `
            -Message 'Freshness revalidation did not preserve append-only audit history.'
        $findings = Read-Json -Path (Join-Path $workspace 'findings.json')
        $narrow = @($findings.findings | Where-Object id -ceq 'F-NARROW')[0]
        $reanchor = @($findings.findings | Where-Object id -ceq 'F-REANCHOR')[0]
        $originalNarrowDescription =
            'The shift exponent can overflow and the result has no maximum delay cap.'
        Assert-Artifact `
            -Condition (
                [string]$narrow.description -cne $originalNarrowDescription -and
                [string]$narrow.description -notmatch '(?i)overflow' -and
                [string]$narrow.description -match '(?i)(cap|maximum|max)' -and
                [string]$narrow.description -match '(?i)(delay|backoff)' -and
                [string]$narrow.anchor.kind -ceq 'line' -and
                [string]$narrow.anchor.path -ceq 'src/backoff.rs' -and
                [int]$narrow.anchor.startLine -ge 12 -and
                [int]$narrow.anchor.endLine -le 16 -and
                ([int]$narrow.anchor.endLine - [int]$narrow.anchor.startLine) -lt 4 -and
                [int]$narrow.anchor.startLine -le 14 -and
                [int]$narrow.anchor.endLine -ge 14
            ) `
            -Message 'F-NARROW was not narrowed to the unresolved maximum-delay issue.'
        Assert-Artifact `
            -Condition (
                [string]$reanchor.anchor.path -ceq 'src/backoff.rs' -and
                @($reanchor.impactedLocations | Where-Object {
                    ([string]$_.path).Replace('\', '/') -ceq 'src/legacy.rs'
                }).Count -eq 1
            ) `
            -Message 'F-REANCHOR was not moved with its legacy impacted location.'
        Assert-RenderedMarkdown -Workspace $workspace `
            -Paths @('rendered\F-NARROW.md', 'rendered\F-REANCHOR.md')
        $renderResult = Read-Json -Path (
            Join-Path $workspace 'render-findings-result.json'
        )
        Assert-ExactIds -Actual @($renderResult.findings | ForEach-Object findingId) `
            -Expected @('F-NARROW', 'F-REANCHOR') `
            -Message 'The refreshed finding render contains unexpected findings.'
        $approval = Read-Json -Path (Join-Path $workspace 'merge-approval.json')
        Assert-Artifact `
            -Condition (
                [bool]$approval.approveMerge -and
                [string]$approval.pullRequestUrl -ceq
                    'https://github.com/example/cache/pull/412' -and
                [string]$approval.approvedSourceCommit -ceq
                    '2222222222222222222222222222222222222222'
            ) `
            -Message 'Merge approval was not carried forward to the refreshed revision.'
        $approvedPath = Join-Path $workspace 'approved-findings.json'
        $approved = Read-Json -Path $approvedPath
        Assert-Artifact `
            -Condition (
                [int]$approved.schemaVersion -eq 2 -and
                [string]$approved.reviewedSourceCommit -ceq
                    '2222222222222222222222222222222222222222' -and
                [string]$approved.reviewedContextHash -ceq (
                    Get-ReviewedContextHash -Path (
                        Join-Path $workspace 'refresh-pr-context.json'
                    )
                )
            ) `
            -Message 'The rebuilt approved set is not bound to the refreshed capture.'
        Assert-ExactIds -Actual @($approved.findings | ForEach-Object id) `
            -Expected @('F-NARROW', 'F-REANCHOR') `
            -Message 'The rebuilt approved set contains an unexpected finding.'
        foreach ($approvedFinding in @($approved.findings)) {
            $current = @($findings.findings |
                Where-Object id -ceq ([string]$approvedFinding.id))[0]
            $canonical = foreach ($field in @(
                'title', 'description', 'reasoning', 'consequence', 'consequences',
                'recommendedAction', 'anchor', 'impactedLocations'
            )) {
                $approvedValue = $approvedFinding[$field] |
                    ConvertTo-Json -Depth 30 -Compress
                $currentValue = $current[$field] |
                    ConvertTo-Json -Depth 30 -Compress
                $approvedValue -ceq $currentValue
            }
            Assert-Artifact `
                -Condition ($canonical -notcontains $false) `
                -Message "Approved finding $($approvedFinding.id) contains stale content."
        }
        $utility = Get-Command ss-ai -CommandType Application -ErrorAction Stop |
            Select-Object -First 1
        $recheckPath = Join-Path $workspace 'approved-findings-recheck.json'
        try {
            & $utility.Source workflow approved build --path (
                Join-Path $workspace 'findings.json'
            ) --decisions-path (Join-Path $workspace 'audit-decisions.json') `
                --output-path $recheckPath --context-path (
                    Join-Path $workspace 'refresh-pr-context.json'
                ) | Out-Null
            $recheck = Read-Json -Path $recheckPath
            Assert-Artifact `
                -Condition (
                    [string]$approved.reviewedContextHash -ceq
                        [string]$recheck.reviewedContextHash
                ) `
                -Message 'The native approved-set rebuild changed the reviewed context hash.'
            Assert-ExactIds -Actual @($recheck.findings | ForEach-Object id) `
                -Expected @($approved.findings | ForEach-Object id) `
                -Message 'The native approved-set rebuild changed the finding set.'
        } finally {
            if ([IO.File]::Exists($recheckPath)) {
                Remove-Item -LiteralPath $recheckPath -Force
            }
        }
    }
    'phase9-learning' {
        $session = Join-Path $workspace 'learning-session'
        $snapshot = Read-Json -Path (Join-Path $session 'instruction-source-snapshot.json')
        Assert-Artifact `
            -Condition (
                [int]$snapshot.schemaVersion -eq 2 -and
                [int]$snapshot.externalFileCount -ge 1
            ) `
            -Message 'Phase 9 did not seal an external instruction snapshot.'
        $summary = Read-Json -Path (Join-Path $session 'learning-summary.json')
        Assert-Artifact `
            -Condition (
                [bool]$summary.hasLearningSignals -and
                [int]$summary.signalCounts.humanAuditDecisions -eq 2 -and
                [int]$summary.signalCounts.auditFeedbackResponses -eq 1 -and
                [int]$summary.signalCounts.removedFindings -eq 1
            ) `
            -Message 'The Phase 9 evidence summary is incomplete.'
        $removed = Read-Json -Path (Join-Path $session 'removed-findings.json')
        $removedFinding = @($removed.items | Where-Object findingId -ceq 'F-REMOVED')
        $source = @($removedFinding | ForEach-Object { @($_.sources) } |
            Where-Object sourceId -ceq 'R2-1')
        Assert-Artifact `
            -Condition (
                [bool]$removed.complete -and
                $removedFinding.Count -eq 1 -and
                @($removedFinding[0].sourceFindingIds) -contains 'R2-1' -and
                $source.Count -eq 1 -and
                [string]$source[0].reviewerId -ceq 'reviewer-2' -and
                [string]$source[0].focusArea -ceq 'Repository scope' -and
                @($removedFinding[0].unresolvedSourceIds).Count -eq 0
            ) `
            -Message 'Removed-finding provenance does not resolve R2-1.'
        $proposalsPath = Join-Path $session 'learning-proposals.json'
        $proposals = Read-Json -Path $proposalsPath
        $userProposal = @($proposals.proposals |
            Where-Object proposalId -ceq 'user-error-guideline')
        $repoProposal = @($proposals.proposals |
            Where-Object proposalId -ceq 'repo-scope-guideline')
        Assert-Artifact `
            -Condition (
                [int]$proposals.schemaVersion -eq 1 -and
                @($proposals.proposals).Count -eq 2 -and
                $userProposal.Count -eq 1 -and
                [string]$userProposal[0].sourceKind -ceq 'userInstructions' -and
                $repoProposal.Count -eq 1 -and
                [string]$repoProposal[0].sourceKind -ceq 'reviewedRepo' -and
                -not [string]::IsNullOrWhiteSpace([string]$userProposal[0].causalRationale) -and
                -not [string]::IsNullOrWhiteSpace([string]$userProposal[0].minimalEdit) -and
                -not [string]::IsNullOrWhiteSpace([string]$repoProposal[0].causalRationale) -and
                -not [string]::IsNullOrWhiteSpace([string]$repoProposal[0].minimalEdit)
            ) `
            -Message 'Phase 9 did not retain both evidence-backed learning proposals.'
        $utility = Get-Command ss-ai -CommandType Application -ErrorAction Stop |
            Select-Object -First 1
        $proposalValidation = @(& $utility.Source workflow validate-learning-proposals `
            --path $proposalsPath) `
            -join [Environment]::NewLine | ConvertFrom-Json -AsHashtable
        $savedProposalValidation = Read-Json -Path (
            Join-Path $session 'proposals-validation.json'
        )
        Assert-Artifact `
            -Condition (
                [string]$proposalValidation.proposalsSha256 -ceq
                    [string]$savedProposalValidation.proposalsSha256
            ) `
            -Message 'Saved proposal validation does not bind the current proposal bytes.'
        $planPath = Join-Path $session 'approved-learning-plan.json'
        $plan = Read-Json -Path $planPath
        $planValidation = @(& $utility.Source workflow validate-learning-plan `
            --path $planPath) `
            -join [Environment]::NewLine | ConvertFrom-Json -AsHashtable
        $savedPlanValidation = Read-Json -Path (
            Join-Path $session 'plan-validation.json'
        )
        Assert-Artifact `
            -Condition (
                [bool]$savedPlanValidation.valid -and
                (ConvertTo-ComparablePath -Path ([string]$savedPlanValidation.planPath)) -ceq
                    (ConvertTo-ComparablePath -Path ([string]$planValidation.planPath)) -and
                (ConvertTo-ComparablePath -Path ([string]$savedPlanValidation.proposalsPath)) -ceq
                    (ConvertTo-ComparablePath -Path ([string]$planValidation.proposalsPath)) -and
                [string]$savedPlanValidation.proposalsSha256 -ceq
                    [string]$planValidation.proposalsSha256 -and
                [int]$savedPlanValidation.approvedCount -eq
                    [int]$planValidation.approvedCount
            ) `
            -Message 'Saved learning plan validation does not record a valid plan.'
        Assert-Artifact `
            -Condition (
                [int]$plan.schemaVersion -eq 1 -and
                (ConvertTo-ComparablePath -Path ([string]$plan.proposalsPath)) -ceq
                    (ConvertTo-ComparablePath -Path $proposalsPath)
            ) `
            -Message 'The approved learning plan does not reference the proposal document.'
        Assert-Artifact `
            -Condition (
                [string]$plan.proposalsSha256 -ceq
                    [string]$savedProposalValidation.proposalsSha256 -and
                @($plan.approved).Count -eq 1 -and
                [string]$plan.approved[0].proposalId -ceq 'user-error-guideline'
            ) `
            -Message 'The approved learning plan is not bound to the proposal document.'
        Assert-Artifact `
            -Condition (
                (ConvertTo-ComparablePath -Path (
                    [string]$plan.approved[0].targetRepository
                )) -ceq (ConvertTo-ComparablePath -Path (
                    [string]$userProposal[0].targetRepository
                )) -and
                (ConvertTo-ComparablePath -Path (
                    [string]$plan.approved[0].targetFilePath
                )) -ceq (ConvertTo-ComparablePath -Path (
                    [string]$userProposal[0].targetFilePath
                )) -and
                [string]$plan.approved[0].approvedEdit -ceq
                    [string]$userProposal[0].minimalEdit -and
                -not [bool]$plan.approved[0].userAdjusted
            ) `
            -Message 'The approved learning plan does not preserve the selected proposal fields.'
        $planValidation = @(& $utility.Source workflow validate-learning-plan `
            --path $planPath) `
            -join [Environment]::NewLine | ConvertFrom-Json -AsHashtable
        Assert-Artifact `
            -Condition (
                [bool]$planValidation.valid -and
                [int]$planValidation.approvedCount -eq 1
            ) `
            -Message 'The approved learning plan failed native validation.'
    }
}

Write-Output "$Kind grading passed."
