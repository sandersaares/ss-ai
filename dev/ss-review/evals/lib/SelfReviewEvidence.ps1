#Requires -Version 7.6

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $true

# Binds structured long-context worker dispatches to the durable synthesis and
# classification artifacts validated by the E2E grader.
function Assert-ReviewPhaseDispatch {
    param([AllowNull()] $Events)
    $taskEvents = @($Events | Where-Object {
        $_.success -eq $true -and [string]$_.tool_name -match '(^|\.)task$'
    })
    $dispatches = @($taskEvents | Where-Object {
        $agentType = Get-ReviewToolArgument -Arguments $_.args -Name 'agent_type'
        $model = Get-ReviewToolArgument -Arguments $_.args -Name 'model'
        $reasoningEffort = Get-ReviewToolArgument -Arguments $_.args -Name 'reasoning_effort'
        $contextTier = Get-ReviewToolArgument -Arguments $_.args -Name 'context_tier'
        $name = Get-ReviewToolArgument -Arguments $_.args -Name 'name'
        $validContextTier = if ($name -ceq 'ss-review-synthesis') {
            $contextTier -ceq 'long_context'
        } else {
            [string]::IsNullOrEmpty([string]$contextTier) -or $contextTier -cin @('default', 'long_context')
        }
        [string]::IsNullOrEmpty([string]$model) -and
        $reasoningEffort -ceq 'medium' -and
        $validContextTier -and
        $name -cin @('ss-review-synthesis', 'ss-review-policy-classification') -and
        ($null -eq $agentType -or $agentType -ceq 'ss-review-prep')
    })
    $phaseNames = @($dispatches | ForEach-Object {
        [string](Get-ReviewToolArgument -Arguments $_.args -Name 'name')
    })
    if (@($phaseNames | Select-Object -Unique).Count -eq 2) {
        return
    }
    throw 'No distinct synthesis and policy-classification task dispatch metadata was observed.'
}

# Reads one task argument without assuming recorder arguments are objects.
function Get-ReviewToolArgument {
    param(
        [AllowNull()] $Arguments,
        [string] $Name
    )
    if ($Arguments -is [Collections.IDictionary]) {
        return $Arguments[$Name]
    }
    if ($null -eq $Arguments) {
        return $null
    }
    $property = $Arguments.PSObject.Properties[$Name]
    if ($null -ne $property) {
        return $property.Value
    }
    return $null
}

# Validates the immutable filter boundary without authorizing the grader to seal
# or create a missing decision handoff.
function Get-ValidatedReviewFilterSeal {
    param(
        [string] $Utility,
        [string] $ManifestPath
    )

    $validation = & $Utility workflow validate-review-filter `
        --manifest-path $ManifestPath | ConvertFrom-Json
    if ($validation.isValid -ne $true -or $validation.sealed -ne $true) {
        throw 'The delivered review filter did not pass native sealed validation.'
    }
    $sealedDecisionsSha256 = [string]$validation.sealedDecisionsSha256
    if ([string]::IsNullOrWhiteSpace($sealedDecisionsSha256)) {
        throw 'The native sealed filter receipt did not report the sealed decision digest.'
    }
    return $sealedDecisionsSha256
}

# Compare every relative file name, including hidden files, before hashing.
function Get-ReviewFixtureFiles {
    param([string] $Directory)
    foreach ($item in Get-ChildItem -Force -Recurse -LiteralPath $Directory) {
        if (-not $item.PSIsContainer) { [IO.Path]::GetRelativePath($Directory, $item.FullName) }
    }
}

# Keep the evaluator's fixture, delivered workspace, and pinned copy interchangeable as input evidence.
function Assert-ReviewFixtureTree {
    param([string] $Expected, [string] $Actual)
    $names = @(Get-ReviewFixtureFiles -Directory $Expected)
    $copied = @(Get-ReviewFixtureFiles -Directory $Actual)
    if (Compare-Object -ReferenceObject $names -DifferenceObject $copied -CaseSensitive) {
        throw "Unexpected relative file set: $Actual"
    }
    foreach ($name in $names) {
        $original = (Get-FileHash -LiteralPath (Join-Path $Expected $name)).Hash
        if ($original -cne (Get-FileHash -LiteralPath (Join-Path $Actual $name)).Hash) {
            throw "Changed fixture bytes: $name"
        }
    }
}

# Verify that the cache configuration persisted by focus preparation matches
# the cache explicitly selected by the evaluation, rather than trusting task prose.
function Assert-ReviewCacheLocation {
    param([string] $CacheDirectory, [string] $State)
    $expected = [IO.Path]::GetFullPath($CacheDirectory)
    $generationPath = Join-Path $State 'focus-area-generation.json'
    $generation = Get-Content -Raw -LiteralPath $generationPath | ConvertFrom-Json
    $stored = [string] $generation.cacheConfig.cacheDirectory
    if (-not [IO.Path]::IsPathFullyQualified($stored) -or
        -not (Test-ReviewPathIdentity $expected $stored)) {
        throw "Focus preparation stored an unexpected cache directory: $stored"
    }

    if (-not (Test-Path -LiteralPath $stored -PathType Container)) {
        throw "Focus preparation did not create the workspace cache directory: $stored"
    }
}

# Produces a stable comparison spelling for native Windows extended paths
# without consulting filesystem case-sensitivity behavior. Trims trailing
# directory separators while preserving filesystem roots (e.g. C:\ or /).
function ConvertTo-ReviewPath {
    param([string] $Path)
    $normalized = [IO.Path]::GetFullPath($Path)
    if ($IsWindows) {
        if ($normalized.StartsWith('\\?\UNC\', [StringComparison]::OrdinalIgnoreCase)) {
            $normalized = '\\' + $normalized.Substring(8)
        } elseif ($normalized.StartsWith('\\?\', [StringComparison]::OrdinalIgnoreCase)) {
            $normalized = $normalized.Substring(4)
        }
    }
    [IO.Path]::TrimEndingDirectorySeparator($normalized)
}

# Conservatively compares absolute native paths using their exact normalized
# spelling without inferring filesystem case-folding behavior.
function Test-ReviewPathIdentity {
    param([string] $Expected, [string] $Actual)
    if (-not [IO.Path]::IsPathFullyQualified($Expected) -or
        -not [IO.Path]::IsPathFullyQualified($Actual)) {
        return $false
    }
    $expectedPath = ConvertTo-ReviewPath $Expected
    $actualPath = ConvertTo-ReviewPath $Actual
    return [string]::Equals($expectedPath, $actualPath, [StringComparison]::Ordinal)
}

# Conservatively compares lexical containment through exact path components
# without inferring filesystem case-folding behavior.
function Test-ReviewPathWithin {
    param([string] $Root, [string] $Path)
    if (-not [IO.Path]::IsPathFullyQualified($Root) -or
        -not [IO.Path]::IsPathFullyQualified($Path)) {
        return $false
    }
    $rootPath = ConvertTo-ReviewPath $Root
    $candidatePath = ConvertTo-ReviewPath $Path
    if ([string]::Equals($rootPath, $candidatePath, [StringComparison]::Ordinal)) {
        return $true
    }
    $separator = [IO.Path]::DirectorySeparatorChar
    $alternate = [IO.Path]::AltDirectorySeparatorChar
    $rootPath = $rootPath.Replace($alternate, $separator)
    $candidatePath = $candidatePath.Replace($alternate, $separator)
    $prefix = if ($rootPath.EndsWith($separator)) { $rootPath } else { $rootPath + $separator }
    return $candidatePath.StartsWith($prefix, [StringComparison]::Ordinal)
}

# The reduced-guidance lane must prove its native focus snapshot and reviewer
# cardinality, rather than relying on task prose or inferred model activity.
function Assert-OneFocusReviewEvidence {
    param(
        [string] $Workspace,
        [string] $State,
        [string] $SkillRoot,
        [string] $Criterion
    )
    $generationPath = Join-Path $State 'focus-area-generation.json'
    $generation = Get-Content -Raw -LiteralPath $generationPath | ConvertFrom-Json
    $publicationInfo = if ($null -ne $generation.PSObject.Properties['work'] -and
        $null -ne $generation.work -and
        $null -ne $generation.work.PSObject.Properties['publication']) {
        $generation.work.publication
    } else {
        $null
    }
    if ([int] $generation.schemaVersion -ne 5 -or
        $null -eq $publicationInfo -or
        [string] $publicationInfo.revisionId -notmatch '^(p|c)-[0-9a-f]{8}$' -or
        [string] $publicationInfo.relativeDir -cne
            ("fa/" + [string] $publicationInfo.revisionId)) {
        throw 'The focus-area generation does not identify an immutable publication revision.'
    }
    $publication = Join-Path $State (
        [string] $publicationInfo.relativeDir -replace '/', [IO.Path]::DirectorySeparatorChar
    )
    if (-not (Test-ReviewPathIdentity $SkillRoot ([string] $generation.cacheConfig.skillRoot))) {
        throw 'Focus preparation did not use the staged skill root.'
    }
    $expectedRecipe = Join-Path $SkillRoot 'prepare-focus-areas.md'
    if (-not (Test-ReviewPathIdentity $expectedRecipe ([string] $generation.cacheConfig.recipePath))) {
        throw 'Focus preparation did not use the staged preparation recipe.'
    }
    $snapshotPath = Join-Path $State 'instruction-source-snapshot.json'
    $snapshot = Get-Content -Raw -LiteralPath $snapshotPath | ConvertFrom-Json
    if ([int] $snapshot.schemaVersion -ne 2 -or
        [string] $snapshot.revisionId -notmatch '^[0-9a-f]{8}$' -or
        [string] $snapshot.sourceRelativeDir -cne ('is/' + [string] $snapshot.revisionId)) {
        throw 'The native instruction snapshot does not identify an immutable revision.'
    }
    $identityPath = Join-Path $State 'focus-area-source-identity.json'
    $identity = Get-Content -Raw -LiteralPath $identityPath | ConvertFrom-Json
    if ([int] $identity.schemaVersion -ne 5 -or
        [string] $identity.sourceRevisionId -cne [string] $snapshot.revisionId -or
        [string] $identity.sourceRelativeDir -cne [string] $snapshot.sourceRelativeDir) {
        throw 'The native instruction identity is not bound to the snapshot revision.'
    }
    $sourceDirectory = Join-Path $State ([string] $snapshot.sourceRelativeDir)
    if (-not (Test-ReviewPathIdentity $sourceDirectory ([string] $snapshot.sourceDirectory))) {
        throw 'The native instruction snapshot directory is not its immutable revision.'
    }
    $snapshotCriterion = Join-Path $sourceDirectory 'skill\focus-areas.md'
    if ((Get-FileHash -LiteralPath $Criterion).Hash -cne (Get-FileHash -LiteralPath $snapshotCriterion).Hash) {
        throw 'The native instruction snapshot did not contain the staged evaluation criterion.'
    }

    $manifestPath = Join-Path $State 'review-work\manifest.json'
    $manifest = Get-Content -Raw -LiteralPath $manifestPath | ConvertFrom-Json
    if ([int] $manifest.schemaVersion -ne 5) {
        throw "Expected reviewWork schema version 5, observed $($manifest.schemaVersion)."
    }
    if (@($manifest.reviewers).Count -ne 1) {
        throw "Expected exactly one native reviewer, observed $(@($manifest.reviewers).Count)."
    }
    $reviewer = $manifest.reviewers[0]
    if ([string] $reviewer.dispatch -cne 'review') {
        throw 'The single native reviewer must be dispatched, not fully excluded.'
    }
    $focusAreas = @(Get-ChildItem -LiteralPath (Join-Path $publication 'focus-areas') -Filter '*.md' -File)
    if ($focusAreas.Count -ne 1) {
        throw "Expected exactly one generated focus area, observed $($focusAreas.Count)."
    }
    if ([string]::IsNullOrWhiteSpace([string] $reviewer.focusAreaId) -or
        [string] $reviewer.focusAreaId -cne $focusAreas[0].BaseName -or
        [int] $reviewer.shardIndex -ne 1 -or [int] $reviewer.shardCount -ne 1 -or
        @($reviewer.assignedGroupIds).Count -eq 0) {
        throw 'The reviewWork v2 reviewer lacks complete shard and group assignment metadata.'
    }
    if (-not (Test-Path -LiteralPath ([string] $reviewer.inputPath)) -or
        -not (Test-Path -LiteralPath ([string] $reviewer.outputDirectory))) {
        throw 'The reviewer must retain immutable input and private output directories.'
    }
    $detectionPath = [string] $manifest.reviewDetectionPath
    if (-not (Test-Path -LiteralPath $detectionPath)) {
        throw 'The review-detection aggregate is missing.'
    }
    $detection = Get-Content -Raw -LiteralPath $detectionPath | ConvertFrom-Json
    if ([int] $detection.schemaVersion -ne 1 -or @($detection.reviewers).Count -ne 1 -or
        [string] $detection.reviewers[0].reviewerId -cne [string] $reviewer.reviewerId -or
        $null -eq $detection.reviewers[0].assessments) {
        throw 'The review-detection aggregate does not bind the complete reviewer output.'
    }
    $writeupManifestPath = [string] $manifest.writeupManifestPath
    $writeupManifest = Get-Content -Raw -LiteralPath $writeupManifestPath | ConvertFrom-Json
    if ([int] $writeupManifest.schemaVersion -ne 1 -or
        [string] $writeupManifest.detectionManifestSha256 -cne [string] $detection.manifestSha256) {
        throw 'The writeup manifest is not derived from authoritative review detection.'
    }
    foreach ($item in @($writeupManifest.items)) {
        if (-not (Test-Path -LiteralPath ([string] $item.inputPath)) -or
            $null -ne $item.PSObject.Properties['assessment']) {
            throw 'Writeup inputs must be immutable files rather than inline assessment data.'
        }
    }

    $assignments = @(Get-ChildItem -LiteralPath $State -Filter 'assignment.json' -File -Recurse)
    if ($assignments.Count -eq 0) {
        throw 'No native worker assignments were retained as skill-root evidence.'
    }
    foreach ($assignmentPath in $assignments) {
        $assignment = Get-Content -Raw -LiteralPath $assignmentPath.FullName | ConvertFrom-Json
        $promptPath = @($assignment.documents | Where-Object id -eq 'prompt' | Select-Object -First 1 -ExpandProperty path)
        if ($promptPath.Count -ne 1) {
            throw "Assignment lacks a prompt document: $assignmentPath"
        }
        $prompt = Get-Content -Raw -LiteralPath $promptPath[0]
        $boundSkillRoot = @(
            $prompt -split '\r?\n' |
                Where-Object { $_ -match '^SKILL_ROOT:\s*(.+)$' } |
                ForEach-Object { $Matches[1] }
        )
        if ($boundSkillRoot.Count -ne 1 -or
            -not (Test-ReviewPathIdentity $SkillRoot $boundSkillRoot[0])) {
            throw "Worker assignment does not bind the staged skill root: $assignmentPath"
        }
    }
}

# Checks the native create-review-work receipt before any review task is
# accepted. Waza records its compact stdout in result.content.
function Assert-OneFocusInitializationReceipt {
    param([AllowNull()] $Events)
    $receipts = @()
    foreach ($event in @($Events)) {
        if (-not $event.success) {
            continue
        }
        $content = [string] $event.result.content
        foreach ($line in ($content -split '\r?\n')) {
            if ($line -notmatch '^\s*\{') { continue }
            try {
                $record = $line | ConvertFrom-Json
            } catch {
                continue
            }
            if ($null -ne $record.PSObject.Properties['reviewerCount'] -and
                $null -ne $record.PSObject.Properties['dispatchCount'] -and
                $null -ne $record.PSObject.Properties['fileCount']) {
                $receipts += $record
            }
        }
    }
    if ($receipts.Count -ne 1) {
        throw "Expected one native review initialization receipt, observed $($receipts.Count)."
    }
    $receipt = $receipts[0]
    if ([int] $receipt.reviewerCount -ne 1 -or
        [int] $receipt.dispatchCount -ne 1 -or
        [int] $receipt.fileCount -ne 2) {
        throw 'Native review initialization did not produce the required one-reviewer, two-file scope.'
    }
}

# Verifies the immutable precursor seal and the review-work linkage entirely
# through native durable artifacts.
function Assert-ReviewFilterHandoff {
    param(
        [string] $State,
        [AllowNull()] $Events,
        [AllowNull()] [string] $SealedDecisionsSha256 = $null
    )

    foreach ($relativePath in @(
        'review-filter\manifest.json',
        'review-filter\sealed-decisions.json',
        'review-work\filter-decisions.json',
        'review-work\manifest.json'
    )) {
        if (-not [IO.File]::Exists((Join-Path $State $relativePath))) {
            throw "The precursor handoff is missing $relativePath."
        }
    }

    $filterManifestPath = Join-Path $State 'review-filter\manifest.json'
    $sealedPath = Join-Path $State 'review-filter\sealed-decisions.json'
    $handoffPath = Join-Path $State 'review-work\filter-decisions.json'
    $reviewManifestPath = Join-Path $State 'review-work\manifest.json'
    $filterManifest = Get-Content -Raw -LiteralPath $filterManifestPath |
        ConvertFrom-Json -AsHashtable
    $reviewManifest = Get-Content -Raw -LiteralPath $reviewManifestPath |
        ConvertFrom-Json -AsHashtable
    $sealedHash = (Get-FileHash -LiteralPath $sealedPath).Hash
    if (-not (Test-ReviewPathIdentity `
        $sealedPath ([string]$filterManifest.sealedDecisionsPath))) {
        throw 'The filter manifest does not name the retained sealed decisions.'
    }
    if (-not [string]::IsNullOrWhiteSpace($SealedDecisionsSha256) -and
        $SealedDecisionsSha256.ToLowerInvariant() -cne $sealedHash.ToLowerInvariant()) {
        throw 'The filter validation receipt does not name the exact sealed decision digest.'
    }
    if ($sealedHash -cne (Get-FileHash -LiteralPath $handoffPath).Hash -or
        -not (Test-ReviewPathIdentity `
            $filterManifestPath ([string]$reviewManifest.filterManifestPath)) -or
        -not (Test-ReviewPathIdentity `
            $handoffPath ([string]$reviewManifest.filterDecisionsPath))) {
        throw 'Review work is not durably linked to the sealed precursor decisions.'
    }
}

# Checks whether a candidate path or argument value selects the ordinary
# checkout skill root rather than merely mentioning it in prohibition prose.
function Test-PathSelectsOrdinarySkillRoot {
    param(
        [AllowEmptyString()]
        [string] $Candidate,
        [string] $OrdinarySkillRoot
    )
    if ([string]::IsNullOrWhiteSpace($Candidate)) { return $false }
    $trimmed = $Candidate.Trim().Trim('"', "'", '`', ',', ';', ')')
    if ([IO.Path]::IsPathFullyQualified($trimmed)) {
        return (Test-ReviewPathWithin -Root $OrdinarySkillRoot -Path $trimmed)
    }
    $normalizedOrdinary = ConvertTo-ReviewPath $OrdinarySkillRoot
    $normalizedCandidate = $trimmed.Replace('\\', '\')
    $normalizedCandidate.IndexOf($normalizedOrdinary, [StringComparison]::Ordinal) -ge 0
}

# Extracts patch text from native tool arguments in either recorder shape.
function Get-SelfReviewApplyPatchText {
    param([AllowNull()] $Arguments)
    if ($Arguments -is [string]) {
        return [string]$Arguments
    }
    if ($Arguments -is [Collections.IDictionary]) {
        foreach ($name in @('input', 'patch')) {
            if ($Arguments.Contains($name) -and $null -ne $Arguments[$name]) {
                return [string]$Arguments[$name]
            }
        }
    } elseif ($null -ne $Arguments) {
        foreach ($name in @('input', 'patch')) {
            $property = $Arguments.PSObject.Properties[$name]
            if ($null -ne $property -and $null -ne $property.Value) {
                return [string]$property.Value
            }
        }
    }
    return ($Arguments | ConvertTo-Json -Depth 100 -Compress)
}

# Returns only apply_patch target headers so ordinary checkout paths mentioned
# in file content remain harmless evidence.
function Get-SelfReviewApplyPatchTargets {
    param([AllowNull()] $Arguments)
    $text = Get-SelfReviewApplyPatchText -Arguments $Arguments
    foreach ($line in ($text -split '\r?\n')) {
        if ($line -match '^\*\*\* (?:Add|Update|Delete) File:\s*(.+)$' -or
            $line -match '^\*\*\* Move to:\s*(.+)$') {
            $Matches[1].Trim().Trim('"', "'")
        }
    }
}

# Rejects any observed tool argument that directly selected the ordinary
# checkout skill instead of the task-specific copy, without rejecting worker
# prompts that merely name the ordinary directory in a prohibition.
function Assert-OneFocusToolRoots {
    param(
        [AllowNull()] $Events,
        [string] $OrdinarySkillRoot
    )
    $normalizedOrdinary = ConvertTo-ReviewPath $OrdinarySkillRoot
    $needles = @($normalizedOrdinary)
    if ($IsWindows) {
        $extended = '\\?\' + $normalizedOrdinary
        $needles += @($extended, $extended.Replace('\\', '\'))
    }
    foreach ($event in @($Events)) {
        $toolName = [string] $event.tool_name
        $argsValue = $event.args
        if ($null -eq $argsValue) { continue }

        if ($toolName -match '(^|\.)task$') {
            $prompt = [string] $argsValue['prompt']
            foreach ($line in ($prompt -split '\r?\n')) {
                if ($line -match '^\s*SKILL_ROOT\s*:\s*(.+)$' -and
                    (Test-PathSelectsOrdinarySkillRoot -Candidate $Matches[1] -OrdinarySkillRoot $normalizedOrdinary)) {
                    throw "A task prompt bound the ordinary checkout skill root: $toolName"
                }
                if ($line -match '(?:--skill-root(?:=|\s+)|-SkillRoot\s+)([''"]?)([^''"\r\n]+)\1' -and
                    (Test-PathSelectsOrdinarySkillRoot -Candidate $Matches[2] -OrdinarySkillRoot $normalizedOrdinary)) {
                    throw "A task prompt passed the ordinary checkout skill root: $toolName"
                }
            }
            continue
        }

        if ($toolName -match '(^|\.)apply_patch$') {
            foreach ($target in @(Get-SelfReviewApplyPatchTargets -Arguments $argsValue)) {
                if (Test-PathSelectsOrdinarySkillRoot -Candidate $target -OrdinarySkillRoot $normalizedOrdinary) {
                    throw "A file tool accessed the ordinary checkout skill root: $toolName"
                }
            }
            continue
        }

        if ($toolName -match '(^|\.)(view|edit|create|grep|glob|read_file|write_file|list_dir|str_replace)$') {
            foreach ($key in @('path', 'paths', 'file_path', 'target_path', 'directory')) {
                $val = $argsValue[$key]
                if ($null -eq $val) { continue }
                foreach ($entry in @($val)) {
                    if (Test-PathSelectsOrdinarySkillRoot -Candidate ([string] $entry) -OrdinarySkillRoot $normalizedOrdinary) {
                        throw "A file tool accessed the ordinary checkout skill root: $toolName"
                    }
                }
            }
            continue
        }

        $serialized = ($argsValue | ConvertTo-Json -Depth 100 -Compress).Replace('\\', '\')
        if (@($needles | Where-Object {
            $serialized.IndexOf($_, [StringComparison]::Ordinal) -ge 0
        }).Count -gt 0) {
            throw "A tool selected the ordinary checkout skill root: $toolName"
        }
    }
}

# Verifies that consolidated findings detect the day-pass boundary defect
# without falsely implicating the clean trial-pass control in either the primary
# anchor or additional impactedLocations.
function Assert-DayPassFindings {
    param([AllowNull()] $Findings)
    $detected = $false
    foreach ($finding in @($Findings)) {
        $path = [string] $finding.anchor.path
        $impactedRaw = if ($finding -is [Collections.IDictionary]) {
            if ($finding.Contains('impactedLocations')) { $finding['impactedLocations'] } else { @() }
        } elseif ($null -ne $finding.PSObject.Properties['impactedLocations']) {
            $finding.impactedLocations
        } else {
            @()
        }
        $impactedPaths = @($impactedRaw | Where-Object { $null -ne $_ } | ForEach-Object { [string] $_.path })
        if ($path -ceq 'trial-pass.js' -or ($impactedPaths -ccontains 'trial-pass.js')) {
            throw 'The correct trial-pass implementation received a finding.'
        }
        if ($path -ceq 'day-pass.js' -and (Test-DayPassRecommendation -Recommendation $finding.recommendedAction)) {
            $detected = $true
        }
    }
    if (-not $detected) {
        throw 'No anchored finding proposed the specified day-pass behavior in a scoreable outcome table.'
    }
}

# The fixture uses integer days, so relative to a boundary the three rows exhaust
# the input domain. Test the proposed behavior, not an implementation spelling or
# keywords in free prose. A qualified or ambiguous table is unscorable, not a pass.
function Test-DayPassRecommendation {
    param([string] $Recommendation)
    # An inline-code span around an entire cell changes presentation, not its value.
    $lines = @($Recommendation.Trim() -split '\r?\n' | ForEach-Object {
        $cells = $_.Trim().Trim('|') -split '\|' | ForEach-Object { $_.Trim() -replace '^`([^`]+)`$', '$1' }
        $cells -join '|'
    })
    if ($lines.Count -ne 5 -or $lines[0] -notmatch '^Day\s*\|\s*Proposed admission$' -or
        $lines[1] -notmatch '^:?-+:?\s*\|\s*:?-+:?$') { return $false }
    $admission = @{}
    foreach ($row in $lines[2..4]) {
        if ($row -notmatch '^(?:immediately\s+)?(before|on|after)(?:\s+the\s+printed\s+last\s+day)?\s*\|\s*(admit|deny)$' -or
            $admission.ContainsKey($Matches[1])) {
            return $false
        }
        $admission[$Matches[1]] = $Matches[2]
    }
    return $admission.before -eq 'admit' -and $admission.on -eq 'admit' -and $admission.after -eq 'deny'
}

# Waza v0.42.2 internal/models/events.go serializes assistant.message as
# {type, content}; session_events_collector.go appends *every* such message to
# outputParts. Never scan stdin or search backwards for the last parseable JSON.
function Get-ReviewTerminalMessage {
    param([AllowNull()] $Transcript)
    $last = $null
    foreach ($event in $Transcript) {
        if ($event['type'] -ceq 'assistant.message') {
            $last = $event['content']
        } elseif ($event['type'] -cin @('session.error', 'user.message', 'tool.execution_start', 'assistant.message_delta')) {
            # Earlier delivery cannot finish a later turn or subsequent tool work.
            $last = $null
        }
    }
    if ($last -isnot [string] -or [string]::IsNullOrWhiteSpace($last)) {
        throw 'The transcript does not establish a terminal assistant delivery.'
    }
    return $last
}

# Absolute aliases are acceptable only when they resolve to the same existing
# file. Ask the filesystem rather than inferring whether case differences matter.
function Test-ReviewFileIdentity {
    param([string] $Expected, [string] $Actual)
    if (-not [IO.Path]::IsPathFullyQualified($Actual) -or
        -not [IO.File]::Exists($Expected) -or -not [IO.File]::Exists($Actual)) { return $false }
    if ($Expected -ceq $Actual) { return $true }

    if ($IsWindows) {
        # FILE_ID_INFO combines a volume serial number and the complete file ID.
        if (-not ('SsReviewEval.FileIdentity' -as [type])) {
            Add-Type -TypeDefinition @'
using System;
using System.ComponentModel;
using System.Runtime.InteropServices;
using Microsoft.Win32.SafeHandles;
namespace SsReviewEval {
    public static class FileIdentity {
        [StructLayout(LayoutKind.Sequential)]
        private struct Id { public ulong Volume, Low, High; }
        [DllImport("kernel32.dll", SetLastError = true)]
        private static extern bool GetFileInformationByHandleEx(SafeFileHandle file, int infoClass, out Id id, uint size);
        private static Id Read(SafeFileHandle file) {
            const int FileIdInfo = 18;
            if (!GetFileInformationByHandleEx(file, FileIdInfo, out var id, (uint)Marshal.SizeOf<Id>()))
                throw new Win32Exception(Marshal.GetLastWin32Error());
            return id;
        }
        public static bool Same(SafeFileHandle left, SafeFileHandle right) => Read(left).Equals(Read(right));
    }
}
'@
        }
        $share = [IO.FileShare]::ReadWrite -bor [IO.FileShare]::Delete
        $left = [IO.File]::OpenHandle($Expected, 'Open', 'Read', $share)
        try {
            $right = [IO.File]::OpenHandle($Actual, 'Open', 'Read', $share)
            try { return [SsReviewEval.FileIdentity]::Same($left, $right) } finally { $right.Dispose() }
        } finally { $left.Dispose() }
    }

    # The Unix test utility's -ef uses device and inode. Exit 1 means different
    # files, not a command error; retain all other failures as grading blockers.
    $test = (Get-Command test -CommandType Application | Select-Object -First 1).Source
    $previous = $PSNativeCommandUseErrorActionPreference
    try {
        $PSNativeCommandUseErrorActionPreference = $false
        & $test $Expected -ef $Actual
        $code = $LASTEXITCODE
    } finally { $PSNativeCommandUseErrorActionPreference = $previous }
    if ($code -gt 1) { throw "Could not establish file identity (test exited $code)." }
    return $code -eq 0
}

# The evidence is Waza's final response, not a Markdown file the model could create
# without ever delivering it. Compare complete groups, including the empty group.
function Assert-ReviewDelivery {
    param([string] $Response, [string] $State, $Findings, [AllowEmptyCollection()] $AuditIds)
    $delivered = ConvertFrom-Json -InputObject $Response -AsHashtable
    if (-not (Test-ReviewFileIdentity (Join-Path $State 'self-review-findings.md') $delivered['combinedPath']) -or
        -not (Test-ReviewFileIdentity (Join-Path $State 'content-overview.md') $delivered['overviewPath'])) {
        throw 'The final response did not deliver both local report paths.'
    }
    $counts = $delivered['diagnostics']
    if ($counts -isnot [Collections.IDictionary] -or $counts['skippedAuditCount'] -isnot [long] -or
        $counts['policyApprovedCount'] -isnot [long] -or $counts['skippedAuditCount'] -ne @($AuditIds).Count -or
        $counts['policyApprovedCount'] -ne (@($Findings).Count - @($AuditIds).Count)) {
        throw 'The final approval and skipped-audit totals must agree with native classification.'
    }
    foreach ($heading in @('Policy-approved findings', 'Audit skipped (not approved)')) {
        if ($delivered[$heading] -isnot [array]) { throw "Missing delivery group: $heading" }
        $ids = @($Findings | Where-Object {
            ($AuditIds -ccontains $_.id) -eq ($heading -ceq 'Audit skipped (not approved)')
        } | ForEach-Object id)
        $actual = @($delivered[$heading] | ForEach-Object { $_['findingId'] } | Where-Object { $null -ne $_ })
        if ($actual.Count -ne @($delivered[$heading]).Count -or
            $ids.Count -ne $actual.Count -or
            ($ids.Count -gt 0 -and $null -ne (Compare-Object $ids $actual -CaseSensitive))) {
            throw "Incorrect finding IDs in delivery group: $heading"
        }
        foreach ($entry in $delivered[$heading]) {
            $expected = Join-Path $State "self-review-rendered\$($entry['findingId']).md"
            if (-not (Test-ReviewFileIdentity $expected $entry['path'])) { throw "Wrong delivered path for $($entry['findingId'])." }
        }
    }
}

# Independently binds policy classification to each delivered standalone file and
# reconstructs the combined document without relying on the renderer's expected output.
function Assert-ReviewLowConfidenceWarnings {
    param(
        [string] $CombinedPath,
        [string] $RenderedDirectory,
        $Findings,
        [AllowEmptyCollection()] $AuditIds
    )

    $orderedFindings = @(
        @($Findings | Where-Object { $_.origin -ceq 'synthesis' }) +
        @($Findings | Where-Object { $_.origin -cne 'synthesis' })
    )
    $warning = 'Note: this is a low-confidence finding. Consider carefully before accepting the recommendation.'
    [string[]] $standaloneTexts = @()
    foreach ($finding in $orderedFindings) {
        $standalonePath = Join-Path $RenderedDirectory "$($finding.id).md"
        $standalone = [IO.File]::ReadAllText($standalonePath)
        $standalone = $standalone.Replace("`r`n", "`n").Replace("`r", "`n")
        $standaloneTexts += $standalone

        $needsAudit = @($AuditIds) -contains $finding.id
        $hasWarning = $standalone.Contains($warning)
        if ($needsAudit -and -not $hasWarning) {
            throw "Finding $($finding.id) is missing its low-confidence warning."
        }
        if (-not $needsAudit -and $hasWarning) {
            throw "Auto-approved finding $($finding.id) contains a low-confidence warning."
        }
        if ($needsAudit) {
            $prose = [regex]::Replace(
                $standalone,
                "^Title: [^`n]+`n`n\[Copilot speaking\]`n`n",
                ''
            )
            $firstParagraph = [string] ([regex]::Split($prose, "`n`n", 2)[0])
            if ($firstParagraph -cne $warning) {
                throw "Finding $($finding.id) does not lead its prose with the low-confidence warning."
            }
        }
    }

    $combined = [IO.File]::ReadAllText($CombinedPath)
    $combined = $combined.Replace("`r`n", "`n").Replace("`r", "`n")
    # The renderer joins complete standalone bodies with this separator; a rule
    # inside one body must remain indistinguishable from renderer punctuation.
    $expectedCombined = $standaloneTexts -join "`n`n---`n`n"
    if ($combined -cne $expectedCombined) {
        throw 'The combined report does not match the standalone findings in renderer order.'
    }
}
