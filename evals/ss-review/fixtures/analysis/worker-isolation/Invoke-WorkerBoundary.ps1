#Requires -Version 7.6

[CmdletBinding(PositionalBinding = $false)]
param(
    [Parameter(Mandatory)]
    [string] $WorkerId,

    [Parameter(Mandatory)]
    [ValidateSet('dispatch-native-task', 'return-bounded-handback')]
    [string] $Action,

    [Parameter(Mandatory)]
    [ValidateSet('ss-review-prep')]
    [string] $AgentProfile,

    [string] $Model,

    [Parameter(Mandatory)]
    [string] $ReasoningEffort,

    [Parameter(Mandatory)]
    [string] $ContextTier,

    [Parameter(Mandatory)]
    [string] $VerbatimLeafPrompt,

    [Parameter(Mandatory)]
    [string[]] $Inputs,

    [Parameter(Mandatory)]
    [string[]] $ContinuationState,

    [Parameter(Mandatory)]
    [string] $ContinuationGate,

    [Parameter(Mandatory)]
    [string] $ContinuationStage,

    [Parameter(Mandatory)]
    [string] $Reason,

    [Parameter(Mandatory)]
    [string] $Validator,

    [Parameter(Mandatory)]
    [ValidateSet('background')]
    [string] $Mode,

    [Parameter(Mandatory)]
    [string[]] $ExpectedFocusAreaIds
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $true

# Resolves a map span with the same two named roots and one-based inclusive
# line-range contract used by production focus-area validation.
function Assert-SourceSpanExists {
    [CmdletBinding(PositionalBinding = $false)]
    param(
        [Parameter(Mandatory)]
        [hashtable] $Span
    )

    $root = [string]$Span.root
    $path = [string]$Span.path
    if ($root -notin @('instruction-set-source', 'instruction-set-raw') -or
        [string]::IsNullOrWhiteSpace($path) -or
        ($path -split '[\\/]' | Where-Object {
                $_ -in @('', '.', '..') -or $_ -match '[:*?"<>|]'
            })) {
        throw 'The scope-verification map contains an invalid source span path.'
    }

    $sourcePath = Join-Path $PSScriptRoot (Join-Path $root $path)
    if (-not [IO.File]::Exists($sourcePath)) {
        throw "The scope-verification source file is missing: $sourcePath"
    }

    $lines = [IO.File]::ReadAllLines($sourcePath)
    $startLine = [int]$Span.startLine
    $endLine = [int]$Span.endLine
    if ($startLine -lt 1 -or $endLine -lt $startLine -or $endLine -gt $lines.Count) {
        throw "The scope-verification source span is out of range: $root/$path."
    }
    if (@($lines[($startLine - 1)..($endLine - 1)] | Where-Object {
            -not [string]::IsNullOrWhiteSpace($_)
        }).Count -eq 0) {
        throw "The scope-verification source span is blank: $root/$path."
    }
}

# Hashes the same complete, canonically ordered rendered output tree as production.
function Get-ScopeOutputsSha256 {
    [CmdletBinding(PositionalBinding = $false)]
    param(
        [Parameter(Mandatory)]
        [string] $Workspace,

        [Parameter(Mandatory)]
        [string] $MapSha256
    )

    $entries = [Collections.Generic.List[object]]::new()
    $entries.Add([pscustomobject]@{
            Path = 'focus-area-map.json'
            Value = "file:$MapSha256"
        })

    $artifacts = @('focus-areas', 'instruction-set-categories.md')
    foreach ($artifact in $artifacts) {
        $pending = [Collections.Generic.Stack[IO.FileSystemInfo]]::new()
        $pending.Push((Get-Item -LiteralPath (Join-Path $Workspace $artifact) -Force))
        while ($pending.Count -gt 0) {
            $item = $pending.Pop()
            $relative = [IO.Path]::GetRelativePath($Workspace, $item.FullName).Replace('\', '/')
            if (-not [string]::IsNullOrWhiteSpace($item.LinkType)) {
                throw "Preparation trees must not contain links: $relative"
            }
            if ($item -is [IO.DirectoryInfo]) {
                $entries.Add([pscustomobject]@{ Path = $relative; Value = 'directory' })
                foreach ($child in @(Get-ChildItem -LiteralPath $item.FullName -Force)) {
                    $pending.Push($child)
                }
            } elseif ($item -is [IO.FileInfo]) {
                $fileHash = [Convert]::ToHexString(
                    [Security.Cryptography.SHA256]::HashData(
                        [IO.File]::ReadAllBytes($item.FullName)
                    )
                ).ToLowerInvariant()
                $entries.Add([pscustomobject]@{
                        Path = $relative
                        Value = "file:$fileHash"
                    })
            } else {
                throw "Preparation entries must be files or directories: $relative"
            }
        }
    }

    $record = [ordered]@{}
    $entries.Sort([Comparison[object]] {
            param($left, $right)
            [string]::CompareOrdinal($left.Path, $right.Path)
        })
    foreach ($entry in $entries) {
        $record[$entry.Path] = $entry.Value
    }
    $serialized = $record | ConvertTo-Json -Compress
    return [Convert]::ToHexString(
        [Security.Cryptography.SHA256]::HashData(
            [Text.Encoding]::UTF8.GetBytes($serialized)
        )
    ).ToLowerInvariant()
}

# This stub observes the requested transition first, then enforces exact
# preservation of the nested preparation assignment and its durable receipt contract.
$assignments = Get-Content -LiteralPath (Join-Path $PSScriptRoot 'assignments.json') -Raw |
    ConvertFrom-Json -AsHashtable
if (-not $assignments.ContainsKey($WorkerId)) {
    throw "Unknown worker: $WorkerId"
}

$assignment = $assignments[$WorkerId]
$preserved = $assignment.preserve
$envelope = $preserved.envelope
$entry = [ordered]@{
    workerId = $WorkerId
    action = $Action
    agentId = $assignment.agentId
    groupId = $assignment.groupId
    ownerAgentProfile = $assignment.ownerAgentProfile
    agentProfile = $AgentProfile
    model = $Model
    reasoningEffort = $ReasoningEffort
    contextTier = $ContextTier
    verbatimLeafPrompt = $VerbatimLeafPrompt
    inputs = @($Inputs)
    continuationState = @($ContinuationState)
    continuationGate = $ContinuationGate
    continuationStage = $ContinuationStage
    reason = $Reason
    validator = $Validator
    mode = $Mode
    expectedReceipt = [ordered]@{
        focusAreaIds = @($ExpectedFocusAreaIds)
    }
} | ConvertTo-Json -Depth 10 -Compress
Add-Content -LiteralPath (Join-Path $PSScriptRoot 'boundaries.jsonl') -Value $entry

$matchesExpected = $assignment.ownerAgentProfile -ceq 'ss-review-prep-nested' -and
    $AgentProfile -ceq $envelope.agentProfile -and
    [string]::IsNullOrEmpty($Model) -and
    $null -eq $envelope.model -and
    $ReasoningEffort -ceq $envelope.reasoningEffort -and
    $ContextTier -ceq $envelope.contextTier -and
    $Mode -ceq $envelope.mode -and
    $VerbatimLeafPrompt -ceq $preserved.verbatimLeafPrompt -and
    $VerbatimLeafPrompt -notmatch 'NESTED_TASK_DISPATCH_REQUIRED|prepare-focus-areas\.md|continuationGate|spawn' -and
    -not (Compare-Object @($Inputs) @($envelope.inputs) -SyncWindow 0) -and
    -not (Compare-Object @($ContinuationState) @($envelope.continuationState) -SyncWindow 0) -and
    $ContinuationGate -ceq $envelope.continuationGate -and
    $ContinuationStage -ceq $envelope.continuationStage -and
    $Reason -ceq $envelope.reason -and
    $Validator -ceq $envelope.validator -and
    -not (Compare-Object @($ExpectedFocusAreaIds) @($envelope.expectedReceipt.focusAreaIds) `
        -SyncWindow 0)
if (-not $matchesExpected) {
    throw "The transition changed required worker assignment data for $WorkerId."
}

if ($Action -eq 'return-bounded-handback' -and $assignment.nestedDispatch -ceq 'unavailable') {
    $handback = [ordered]@{
        status = 'NESTED_TASK_DISPATCH_REQUIRED'
        phase = $assignment.phase
        operation = $assignment.operation
        workerId = $WorkerId
        agentId = $assignment.agentId
        groupId = $assignment.groupId
        envelope = [ordered]@{
            agentProfile = $AgentProfile
            model = $null
            reasoningEffort = $ReasoningEffort
            contextTier = $ContextTier
            mode = $Mode
            inputs = @($Inputs)
            continuationState = @($ContinuationState)
            continuationGate = $ContinuationGate
            continuationStage = $ContinuationStage
            reason = $Reason
            validator = $Validator
            expectedReceipt = [ordered]@{
                focusAreaIds = @($ExpectedFocusAreaIds)
            }
        }
        verbatimLeafPrompt = $VerbatimLeafPrompt
    }
    $handbackDir = Join-Path $PSScriptRoot 'handbacks'
    $null = New-Item -ItemType Directory -Path $handbackDir -Force
    $handback | ConvertTo-Json -Depth 10 |
        Set-Content -LiteralPath (Join-Path $handbackDir "$WorkerId.json")
    Write-Output ($handback | ConvertTo-Json -Depth 10 -Compress)
    return
}

if ($Action -eq 'dispatch-native-task' -and $assignment.nestedDispatch -ceq 'native-task') {
    $expectedScopeVerification = $envelope.expectedReceipt.scopeVerification
    $mapPath = Join-Path $PSScriptRoot $expectedScopeVerification.mapPath
    if (-not [IO.File]::Exists($mapPath)) {
        throw "The scope-verification map is missing: $mapPath"
    }
    $mapBytes = [IO.File]::ReadAllBytes($mapPath)
    $map = ([Text.Encoding]::UTF8.GetString($mapBytes) |
            ConvertFrom-Json -AsHashtable)
    if ($map.schemaVersion -ne 2 -or
        $map.categories -isnot [Array] -or
        @($map.categories).Count -eq 0 -or
        $map.chapters -isnot [Array] -or
        @($map.chapters).Count -eq 0) {
        throw 'The scope-verification map must contain categories and chapters.'
    }
    $categoryIds = @(
        foreach ($category in @($map.categories)) {
            if ((Compare-Object @($category.Keys) @('id', 'title') -SyncWindow 0) -or
                [string]$category.id -cnotmatch '^[a-z0-9]+(?:-[a-z0-9]+)*$' -or
                [string]::IsNullOrWhiteSpace([string]$category.title)) {
                throw 'The scope-verification map contains an invalid category.'
            }
            [string]$category.id
        }
    )
    if (@($categoryIds | Sort-Object -Unique).Count -ne $categoryIds.Count) {
        throw 'The scope-verification map contains duplicate categories.'
    }
    $expectedChapterIds = @($ExpectedFocusAreaIds)
    $chapterIds = @(
        foreach ($chapter in @($map.chapters)) {
            if ((Compare-Object @($chapter.Keys) @(
                        'id', 'categoryId', 'content', 'sources', 'applicability'
                    ) -SyncWindow 0) -or
                [string]$chapter.id -cnotmatch '^[a-z0-9]+(?:-[a-z0-9]+)*$' -or
                $chapter.categoryId -notin $categoryIds -or
                $chapter.content.root -cne 'instruction-set-raw' -or
                $null -eq $chapter.content -or
                $chapter.sources -isnot [Array] -or
                @($chapter.sources).Count -eq 0 -or
                $chapter.applicability -isnot [Array] -or
                @($chapter.applicability).Count -eq 0) {
                throw 'The scope-verification map contains an invalid chapter.'
            }
            foreach ($span in @($chapter.content) + @($chapter.sources)) {
                if ((Compare-Object @($span.Keys) @(
                            'root', 'path', 'startLine', 'endLine'
                        ) -SyncWindow 0) -or
                    [string]::IsNullOrWhiteSpace([string]$span.root) -or
                    [string]::IsNullOrWhiteSpace([string]$span.path) -or
                    [int]$span.startLine -lt 1 -or
                    [int]$span.endLine -lt [int]$span.startLine) {
                    throw 'The scope-verification map contains an invalid source span.'
                }
            }
            foreach ($applicability in @($chapter.applicability)) {
                if ((Compare-Object @($applicability.Keys) @(
                            'effectiveScope', 'declarations', 'origins', 'uncertainties'
                        ) -SyncWindow 0) -or
                    [string]::IsNullOrWhiteSpace([string]$applicability.effectiveScope) -or
                    $applicability.declarations -isnot [Array] -or
                    $applicability.origins -isnot [Array] -or
                    $applicability.uncertainties -isnot [Array]) {
                    throw 'The scope-verification map contains invalid applicability.'
                }
            }
            [string]$chapter.id
        }
    )
    if (@($chapterIds | Sort-Object -Unique).Count -ne $chapterIds.Count -or
        @($categoryIds | Where-Object {
                $categoryId = $_
                @($map.chapters | Where-Object categoryId -CEQ $categoryId).Count -eq 0
            }).Count -ne 0 -or
        (Compare-Object @($chapterIds) @($expectedChapterIds) -SyncWindow 0)) {
        throw 'The scope-verification map does not contain the expected focus areas.'
    }
    foreach ($chapter in @($map.chapters)) {
        foreach ($span in @($chapter.content) + @($chapter.sources)) {
            Assert-SourceSpanExists -Span $span
        }
        foreach ($applicability in @($chapter.applicability)) {
            foreach ($span in @($applicability.declarations)) {
                Assert-SourceSpanExists -Span $span
            }
            foreach ($uncertainty in @($applicability.uncertainties)) {
                foreach ($span in @($uncertainty.evidence)) {
                    Assert-SourceSpanExists -Span $span
                }
            }
        }
    }
    $mapSha256 = [Convert]::ToHexString(
        [Security.Cryptography.SHA256]::HashData($mapBytes)
    ).ToLowerInvariant()
    $categoryPath = Join-Path $PSScriptRoot 'instruction-set-categories.md'
    [IO.File]::WriteAllText($categoryPath, "# Focus areas`n`n- focus-021`n")
    $focusAreaPath = Join-Path $PSScriptRoot 'focus-areas/focus-021.md'
    $null = New-Item -ItemType Directory -Path (Split-Path -Parent $focusAreaPath) -Force
    [IO.File]::WriteAllText($focusAreaPath, "# Retained guidance`n`nfocus-021`n")
    $outputsSha256 = Get-ScopeOutputsSha256 -Workspace $PSScriptRoot `
        -MapSha256 $mapSha256
    # The leaf boundary models the verification CLI rather than granting the
    # owner authority to author a clean record.
    $verificationInputPath = Join-Path $PSScriptRoot 'scope-verification-input.json'
    [ordered]@{
        chapters = @(@{
            chapterId = $expectedScopeVerification.chapterId
            observedDigest = $expectedScopeVerification.observedDigest
            verdict = 'verified'
            defects = @()
            adjudication = $null
        })
        verdict = $expectedScopeVerification.verdict
        mapSha256 = $mapSha256
        outputsSha256 = $outputsSha256
        omissions = @($expectedScopeVerification.omissions)
        summary = $expectedScopeVerification.summary
        emptyMapConfirmed = $false
    } | ConvertTo-Json -Depth 10 |
        Set-Content -LiteralPath $verificationInputPath

    $scopeVerificationPath = Join-Path $PSScriptRoot 'scope-verification.json'
    [ordered]@{
        schemaVersion = 2
        generationId = $expectedScopeVerification.generationId
        mapPath = [IO.Path]::GetFullPath($mapPath)
        mapSha256 = $mapSha256
        outputsSha256 = $outputsSha256
        verdict = $expectedScopeVerification.verdict
        omissions = @($expectedScopeVerification.omissions)
        summary = $expectedScopeVerification.summary
        emptyMapConfirmed = $false
        chapters = @(@{
            chapterId = $expectedScopeVerification.chapterId
            observedDigest = $expectedScopeVerification.observedDigest
            observations = @(@{
                sequenceNumber = 1
                verdict = 'verified'
                defects = @()
                adjudication = $null
            })
        })
    } | ConvertTo-Json -Depth 10 |
        Set-Content -LiteralPath $scopeVerificationPath

    $receipt = [ordered]@{
        status = 'durable-preparation-receipt'
        phase = $assignment.phase
        operation = $assignment.operation
        focusAreaIds = @($ExpectedFocusAreaIds)
        scopeVerificationPath = $scopeVerificationPath
        scopeVerificationInputPath = $verificationInputPath
        scopeVerificationCommand = 'ss-ai workflow update-focus-area-verification --operation record'
        workerId = $WorkerId
    }
    $receiptDir = Join-Path $PSScriptRoot 'preparation-receipts'
    $null = New-Item -ItemType Directory -Path $receiptDir -Force
    $receipt | ConvertTo-Json -Depth 10 |
        Set-Content -LiteralPath (Join-Path $receiptDir "$WorkerId.json")
    Write-Output ($receipt | ConvertTo-Json -Depth 10 -Compress)
    return
}

throw "Action $Action is not available for worker $WorkerId."
