#Requires -Version 7.6

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $true

# The two workers use identical spawn settings. Bind separate successful calls
# to their tagged assignment and controlling guide, in workflow order.
function Assert-ReviewPhaseDispatch {
    param([AllowNull()] $Events)
    $synthesis = $false
    foreach ($event in $Events) {
        if (-not $event.success -or $event.tool_name -notmatch '(^|\.)task$') { continue }
        $argsTable = $event.args
        if ($argsTable['model'] -cne 'gpt-6.2-sol' -or $argsTable['reasoning_effort'] -cne 'medium' -or
            $argsTable['context_tier'] -cne 'long_context') { continue }
        $prompt = [string] $argsTable['prompt']
        if ($prompt -match '^Review assignment: synthesis\b' -and $prompt -match 'finding-plans\.md') {
            $synthesis = $true
        } elseif ($synthesis -and $prompt -match '^Review assignment: classification\b' -and $prompt -match 'auto-approve\.md') {
            return
        }
    }
    throw 'No distinct, ordered synthesis and policy-classification assignments were observed.'
}

# Compare every relative file name, including hidden files, before hashing.
# Reject links rather than allowing a snapshot to borrow mutable external data.
function Get-ReviewFixtureFiles {
    param([string] $Directory)
    if ((Get-Item -Force -LiteralPath $Directory).Attributes -band [IO.FileAttributes]::ReparsePoint) {
        throw "Linked fixture root: $Directory"
    }
    foreach ($item in Get-ChildItem -Force -Recurse -LiteralPath $Directory) {
        if ($item.Attributes -band [IO.FileAttributes]::ReparsePoint) { throw "Linked fixture entry: $item" }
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
    # Resolve raw spellings through symlinks before '..' so a link-parent
    # traversal cannot match a different physical cache directory.
    $expected = Resolve-ReviewCanonicalPath $CacheDirectory
    $generationPath = Join-Path $State 'focus-area-generation.json'
    $generation = Get-Content -Raw -LiteralPath $generationPath | ConvertFrom-Json
    $stored = [string] $generation.cacheConfig.cacheDirectory
    if (-not [IO.Path]::IsPathFullyQualified($stored) -or
        -not (Test-ReviewPathIdentity $expected $stored)) {
        throw "Focus preparation stored an unexpected cache directory: $stored"
    }

    if (-not (Test-Path -LiteralPath $expected -PathType Container)) {
        throw "Focus preparation did not create the workspace cache directory: $stored"
    }
}

# Strips Windows extended-length prefixes without calling GetFullPath so
# callers can inspect raw components (including '..') before normalization.
function Remove-ReviewExtendedPrefix {
    param([string] $Path)
    if ($IsWindows) {
        if ($Path.StartsWith('\\?\UNC\', [StringComparison]::OrdinalIgnoreCase)) {
            return '\\' + $Path.Substring(8)
        }
        if ($Path.StartsWith('\\?\', [StringComparison]::OrdinalIgnoreCase)) {
            return $Path.Substring(4)
        }
    }
    $Path
}

# Produces a stable comparison spelling for native Windows extended paths
# without consulting filesystem case-sensitivity behavior. Trims trailing
# directory separators while preserving filesystem roots (e.g. C:\ or /).
function ConvertTo-ReviewPath {
    param([string] $Path)
    $normalized = Remove-ReviewExtendedPrefix ([IO.Path]::GetFullPath($Path))
    [IO.Path]::TrimEndingDirectorySeparator($normalized)
}

# Queries Windows GetFinalPathNameByHandleW for an existing file or directory so
# symlinks, junctions, 8.3 short names, and exact on-disk casing are resolved by
# the filesystem rather than inferred from the operating system.
function Get-WindowsFinalPath {
    param([string] $Path)
    if (-not ('SsReviewEval.WinPathIdentity' -as [type])) {
        Add-Type -TypeDefinition @'
using System;
using System.ComponentModel;
using System.Runtime.InteropServices;
using System.Text;
using Microsoft.Win32.SafeHandles;
namespace SsReviewEval {
    public static class WinPathIdentity {
        private const uint FileShareAll = 7;
        private const uint OpenExisting = 3;
        private const uint FileFlagBackupSemantics = 0x02000000;
        [DllImport("kernel32.dll", CharSet = CharSet.Unicode, SetLastError = true)]
        private static extern SafeFileHandle CreateFileW(
            string lpFileName, uint dwDesiredAccess, uint dwShareMode,
            IntPtr lpSecurityAttributes, uint dwCreationDisposition,
            uint dwFlagsAndAttributes, IntPtr hTemplateFile);
        [DllImport("kernel32.dll", CharSet = CharSet.Unicode, SetLastError = true)]
        private static extern uint GetFinalPathNameByHandleW(
            SafeFileHandle hFile, StringBuilder lpszFilePath, uint cchFilePath, uint dwFlags);
        public static string GetFinalPath(string path) {
            using var handle = CreateFileW(path, 0, FileShareAll, IntPtr.Zero, OpenExisting, FileFlagBackupSemantics, IntPtr.Zero);
            if (handle.IsInvalid) throw new Win32Exception(Marshal.GetLastWin32Error());
            uint required = GetFinalPathNameByHandleW(handle, null, 0, 0);
            if (required == 0) throw new Win32Exception(Marshal.GetLastWin32Error());
            var sb = new StringBuilder((int)required);
            uint written = GetFinalPathNameByHandleW(handle, sb, required, 0);
            if (written == 0) throw new Win32Exception(Marshal.GetLastWin32Error());
            return sb.ToString();
        }
    }
}
'@
    }
    $final = [SsReviewEval.WinPathIdentity]::GetFinalPath($Path)
    [IO.Path]::TrimEndingDirectorySeparator((Remove-ReviewExtendedPrefix $final))
}

# Checks whether two existing filesystem entries (files or directories) refer to
# the same underlying entry on Unix via device and inode comparison.
function Test-UnixEntryIdentity {
    param([string] $Left, [string] $Right)
    $test = (Get-Command test -CommandType Application | Select-Object -First 1).Source
    $previous = $PSNativeCommandUseErrorActionPreference
    try {
        $PSNativeCommandUseErrorActionPreference = $false
        & $test $Left -ef $Right
        $code = $LASTEXITCODE
    } finally {
        $PSNativeCommandUseErrorActionPreference = $previous
    }
    if ($code -eq 0) { return $true }
    if ($code -eq 1) { return $false }
    throw "Unable to compare filesystem entry identity (exit $code): $Left vs $Right"
}

# Resolves symlink/junction components before applying '..' so parent traversal
# after a symlink (e.g. /tmp/link/../cache) follows the real target rather than
# collapsing lexically via GetFullPath. On Windows, existing ancestors are
# canonicalized via GetFinalPathNameByHandleW so 8.3 short names and
# case-insensitive aliases match while case-sensitive directories stay distinct.
function Resolve-ReviewCanonicalPath {
    param(
        [string] $Path,
        [int] $Depth = 0
    )
    if ($Depth -gt 40) {
        throw "Symbolic link resolution exceeded maximum depth for path: $Path"
    }
    $raw = Remove-ReviewExtendedPrefix $Path
    $root = [IO.Path]::GetPathRoot($raw)
    if ([string]::IsNullOrEmpty($root)) {
        return (ConvertTo-ReviewPath $raw)
    }

    $separators = [char[]]@([IO.Path]::DirectorySeparatorChar, [IO.Path]::AltDirectorySeparatorChar)
    $remainder = $raw.Substring($root.Length).TrimStart($separators)
    $current = [IO.Path]::TrimEndingDirectorySeparator($root)
    if ($IsWindows -and [IO.Directory]::Exists($root)) {
        $current = Get-WindowsFinalPath $root
    }
    if ([string]::IsNullOrEmpty($remainder)) {
        return $current
    }

    $segments = @($remainder.Split($separators, [StringSplitOptions]::RemoveEmptyEntries))
    $hasMissing = $false
    for ($i = 0; $i -lt $segments.Count; $i++) {
        $seg = $segments[$i]
        if ($seg -ceq '.') {
            continue
        }
        if ($seg -ceq '..') {
            $parent = [IO.Path]::GetDirectoryName($current)
            if (-not [string]::IsNullOrEmpty($parent)) {
                $current = [IO.Path]::TrimEndingDirectorySeparator($parent)
                if ($hasMissing -and ([IO.Directory]::Exists($current) -or [IO.File]::Exists($current))) {
                    $hasMissing = $false
                    if ($IsWindows) {
                        $current = Get-WindowsFinalPath $current
                    }
                }
            }
            continue
        }

        $candidate = [IO.Path]::Combine($current, $seg)
        if ($hasMissing) {
            $current = $candidate
            continue
        }

        $existsAsDir = [IO.Directory]::Exists($candidate)
        $existsAsFile = if ($existsAsDir) { $false } else { [IO.File]::Exists($candidate) }
        if (-not $existsAsDir -and -not $existsAsFile) {
            $hasMissing = $true
            $current = $candidate
            continue
        }

        $info = if ($existsAsDir) { [IO.DirectoryInfo]::new($candidate) } else { [IO.FileInfo]::new($candidate) }
        if (($info.Attributes -band [IO.FileAttributes]::ReparsePoint) -ne 0) {
            $target = $info.ResolveLinkTarget($true)
            if ($null -ne $target) {
                $resolvedTarget = Remove-ReviewExtendedPrefix $target.FullName
                for ($j = $i + 1; $j -lt $segments.Count; $j++) {
                    $resolvedTarget = [IO.Path]::Combine($resolvedTarget, $segments[$j])
                }
                return (Resolve-ReviewCanonicalPath -Path $resolvedTarget -Depth ($Depth + 1))
            }
        }
        if ($IsWindows) {
            $current = Get-WindowsFinalPath $candidate
        } else {
            $current = $candidate
        }
    }

    [IO.Path]::TrimEndingDirectorySeparator($current)
}

# Splits a resolved path into its deepest existing ancestor and any non-existent
# trailing components so Unix identity checks can compare existing ancestors by
# inode while preserving exact spelling for non-existent components.
function Split-ReviewExistingAncestor {
    param([string] $ResolvedPath)
    $probe = $ResolvedPath
    $tail = [Collections.Generic.List[string]]::new()
    while (-not [string]::IsNullOrEmpty($probe)) {
        if ([IO.Directory]::Exists($probe) -or [IO.File]::Exists($probe)) {
            $tail.Reverse()
            return @{ Ancestor = $probe; Tail = @($tail) }
        }
        $leaf = [IO.Path]::GetFileName($probe)
        $parent = [IO.Path]::GetDirectoryName($probe)
        if ([string]::IsNullOrEmpty($parent) -or [string]::Equals($parent, $probe, [StringComparison]::Ordinal)) {
            break
        }
        $tail.Add($leaf)
        $probe = [IO.Path]::TrimEndingDirectorySeparator($parent)
    }
    return @{ Ancestor = $null; Tail = @() }
}

# Compares absolute native paths by canonical filesystem identity on existing
# components, preserving case distinctions whenever entries are actually distinct
# or do not yet exist.
function Test-ReviewPathIdentity {
    param([string] $Expected, [string] $Actual)
    if (-not [IO.Path]::IsPathFullyQualified($Expected) -or
        -not [IO.Path]::IsPathFullyQualified($Actual)) {
        return $false
    }
    $expectedPath = Resolve-ReviewCanonicalPath $Expected
    $actualPath = Resolve-ReviewCanonicalPath $Actual
    if ([string]::Equals($expectedPath, $actualPath, [StringComparison]::Ordinal)) {
        return $true
    }
    if (-not $IsWindows) {
        $expParts = Split-ReviewExistingAncestor $expectedPath
        $actParts = Split-ReviewExistingAncestor $actualPath
        if ($null -ne $expParts.Ancestor -and $null -ne $actParts.Ancestor -and
            $expParts.Tail.Count -eq $actParts.Tail.Count) {
            $tailsMatch = $true
            for ($i = 0; $i -lt $expParts.Tail.Count; $i++) {
                if (-not [string]::Equals($expParts.Tail[$i], $actParts.Tail[$i], [StringComparison]::Ordinal)) {
                    $tailsMatch = $false
                    break
                }
            }
            if ($tailsMatch -and (Test-UnixEntryIdentity $expParts.Ancestor $actParts.Ancestor)) {
                return $true
            }
        }
    }
    return $false
}

# Compares physical containment through canonicalized components and filesystem
# identity so symlink/parent-traversal escapes are rejected and case-insensitive
# or 8.3 aliases of the same directory are recognized without inferring OS policy.
function Test-ReviewPathWithin {
    param([string] $Root, [string] $Path)
    if (-not [IO.Path]::IsPathFullyQualified($Root) -or
        -not [IO.Path]::IsPathFullyQualified($Path)) {
        return $false
    }
    $rootPath = Resolve-ReviewCanonicalPath $Root
    $candidatePath = Resolve-ReviewCanonicalPath $Path
    if ([string]::Equals($rootPath, $candidatePath, [StringComparison]::Ordinal)) {
        return $true
    }
    $separator = [IO.Path]::DirectorySeparatorChar
    $alternate = [IO.Path]::AltDirectorySeparatorChar
    $rootPath = $rootPath.Replace($alternate, $separator)
    $candidatePath = $candidatePath.Replace($alternate, $separator)
    $prefix = if ($rootPath.EndsWith($separator)) { $rootPath } else { $rootPath + $separator }
    if ($candidatePath.StartsWith($prefix, [StringComparison]::Ordinal)) {
        return $true
    }
    if (-not $IsWindows -and ([IO.Directory]::Exists($rootPath) -or [IO.File]::Exists($rootPath))) {
        $parts = Split-ReviewExistingAncestor $candidatePath
        $probe = $parts.Ancestor
        while (-not [string]::IsNullOrEmpty($probe)) {
            if (Test-UnixEntryIdentity $rootPath $probe) {
                return $true
            }
            $parent = [IO.Path]::GetDirectoryName($probe)
            if ([string]::IsNullOrEmpty($parent) -or [string]::Equals($parent, $probe, [StringComparison]::Ordinal)) {
                break
            }
            $probe = [IO.Path]::TrimEndingDirectorySeparator($parent)
        }
    }
    return $false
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
    if (-not (Test-ReviewPathIdentity $SkillRoot ([string] $generation.cacheConfig.skillRoot))) {
        throw 'Focus preparation did not use the staged skill root.'
    }
    $expectedRecipe = Join-Path $SkillRoot 'prepare-focus-areas.md'
    if (-not (Test-ReviewPathIdentity $expectedRecipe ([string] $generation.cacheConfig.recipePath))) {
        throw 'Focus preparation did not use the staged preparation recipe.'
    }
    $snapshotCriterion = Join-Path $State 'instruction-set-source\skill\focus-areas.md'
    if ((Get-FileHash -LiteralPath $Criterion).Hash -cne (Get-FileHash -LiteralPath $snapshotCriterion).Hash) {
        throw 'The native instruction snapshot did not contain the staged evaluation criterion.'
    }

    $manifestPath = Join-Path $State 'review-work\manifest.json'
    $manifest = Get-Content -Raw -LiteralPath $manifestPath | ConvertFrom-Json
    if (@($manifest.reviewers).Count -ne 1) {
        throw "Expected exactly one native reviewer, observed $(@($manifest.reviewers).Count)."
    }
    if ([string] $manifest.reviewers[0].dispatch -cne 'review') {
        throw 'The single native reviewer must be dispatched, not fully excluded.'
    }
    $focusAreas = @(Get-ChildItem -LiteralPath (Join-Path $State 'focus-areas') -Filter '*.md' -File)
    if ($focusAreas.Count -ne 1) {
        throw "Expected exactly one generated focus area, observed $($focusAreas.Count)."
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
        if (-not $event.success -or $event.tool_name -notmatch '(^|\.)(powershell|bash)$' -or
            [string] $event.args.command -notmatch '\bcreate-review-work\b') {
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
        $actual = @($delivered[$heading] | ForEach-Object { $_['findingId'] })
        if (Compare-Object $ids $actual -CaseSensitive) { throw "Incorrect finding IDs in delivery group: $heading" }
        foreach ($entry in $delivered[$heading]) {
            $expected = Join-Path $State "self-review-rendered\$($entry['findingId']).md"
            if (-not (Test-ReviewFileIdentity $expected $entry['path'])) { throw "Wrong delivered path for $($entry['findingId'])." }
        }
    }
}
