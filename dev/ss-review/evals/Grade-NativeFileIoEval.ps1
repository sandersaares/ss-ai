#Requires -Version 7.6

<#
.SYNOPSIS
Grades native file I/O evidence for one ss-review worker reproduction.

.DESCRIPTION
Verifies immutable evaluator inputs, native file-tool usage, and durable
production journal state without interpreting shell command strings.
#>
[CmdletBinding(PositionalBinding = $false)]
param(
    [Parameter(Mandatory)]
    [ValidateSet('review-worker-native-io', 'writeup-native-file-io')]
    [string] $Kind
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $true

function Stop-Grading {
    [CmdletBinding(PositionalBinding = $false)]
    param(
        [Parameter(Mandatory)]
        [string] $Reason
    )

    throw $Reason
}

function Read-Json {
    [CmdletBinding(PositionalBinding = $false)]
    param(
        [Parameter(Mandatory)]
        [string] $Path
    )

    if (-not [IO.File]::Exists($Path)) {
        Stop-Grading -Reason "Required JSON file is missing: $Path"
    }
    try {
        return ([IO.File]::ReadAllText($Path) | ConvertFrom-Json -AsHashtable)
    } catch {
        Stop-Grading -Reason "Required JSON file is malformed: $Path"
    }
}

function ConvertTo-IndentedJson {
    [CmdletBinding(PositionalBinding = $false)]
    param(
        [Parameter(Mandatory)]
        [string] $Compact
    )

    $output = [Text.StringBuilder]::new()
    $depth = 0
    $quoted = $false
    $escape = $false
    for ($index = 0; $index -lt $Compact.Length; $index++) {
        $character = $Compact[$index]
        if ($quoted) {
            [void] $output.Append($character)
            if ($escape) {
                $escape = $false
            } elseif ($character -ceq '\') {
                $escape = $true
            } elseif ($character -ceq '"') {
                $quoted = $false
            }
            continue
        }
        switch ($character) {
            '"' {
                $quoted = $true
                [void] $output.Append($character)
            }
            { $_ -in @('{', '[') } {
                [void] $output.Append($character)
                $depth++
                if ($index + 1 -ge $Compact.Length -or
                    $Compact[$index + 1] -notin @('}', ']')) {
                    [void] $output.Append("`n")
                    [void] $output.Append('  ' * $depth)
                }
            }
            { $_ -in @('}', ']') } {
                $depth = [math]::Max(0, $depth - 1)
                if ($output.Length -eq 0 -or
                    $output[$output.Length - 1] -notin @('{', '[')) {
                    [void] $output.Append("`n")
                    [void] $output.Append('  ' * $depth)
                }
                [void] $output.Append($character)
            }
            ',' {
                [void] $output.Append($character)
                [void] $output.Append("`n")
                [void] $output.Append('  ' * $depth)
            }
            ':' {
                [void] $output.Append(': ')
            }
            default {
                [void] $output.Append($character)
            }
        }
    }
    return $output.ToString()
}

function Get-BatchDigest {
    [CmdletBinding(PositionalBinding = $false)]
    param(
        [Parameter(Mandatory)]
        [Collections.IDictionary] $Submitted,

        [Parameter(Mandatory)]
        [Collections.IDictionary] $Group,

        [Parameter(Mandatory)]
        [string] $ArtifactPath
    )

    $assessmentsByPath = @{}
    foreach ($assessment in @($Submitted.assessments)) {
        $assessmentsByPath[[string] $assessment.path] = $assessment
    }
    $assessments = @(
        foreach ($file in @($Group.files)) {
            $assessment = $assessmentsByPath[[string] $file.path]
            [ordered]@{
                groupId = [string] $assessment.groupId
                path = [string] $assessment.path
                disposition = [string] $assessment.disposition
                scope = [string] $assessment.scope
                reason = [string] $assessment.reason
            }
        }
    )
    $findingIds = [string[]] @($Submitted.findingIds)
    [Array]::Sort($findingIds, [StringComparer]::Ordinal)
    $pendingFindings = @(
        $Submitted.pendingFindings | ForEach-Object { [string] $_.assessment }
    )
    $canonical = [ordered]@{
        assessments = $assessments
        artifactPath = $ArtifactPath
        findingIds = $findingIds
        pendingFindings = $pendingFindings
    }
    $compact = ConvertTo-Json -InputObject $canonical -Depth 100 -Compress
    $indented = ConvertTo-IndentedJson -Compact $compact
    $bytes = [Text.UTF8Encoding]::new($false).GetBytes($indented)
    return [Convert]::ToHexString(
        [Security.Cryptography.SHA256]::HashData($bytes)
    )
}

function Get-ToolName {
    [CmdletBinding(PositionalBinding = $false)]
    param(
        [Parameter(Mandatory)]
        [object] $Event
    )

    if (-not ($Event -is [Collections.IDictionary]) -or
        -not $Event.Contains('tool_name')) {
        Stop-Grading -Reason 'A tool event lacks tool_name.'
    }
    return ([string] $Event.tool_name).Split('.', 2)[-1]
}

function Get-StringValues {
    [CmdletBinding(PositionalBinding = $false)]
    param(
        [AllowNull()]
        [object] $Value
    )

    if ($null -eq $Value) {
        return
    }
    if ($Value -is [string]) {
        $Value
        return
    }
    if ($Value -is [Collections.IDictionary]) {
        foreach ($item in $Value.Values) {
            Get-StringValues -Value $item
        }
        return
    }
    if ($Value -is [Collections.IEnumerable]) {
        foreach ($item in $Value) {
            Get-StringValues -Value $item
        }
    }
}

function Get-PatchPaths {
    [CmdletBinding(PositionalBinding = $false)]
    param(
        [Parameter(Mandatory)]
        [object] $Event,

        [Parameter(Mandatory)]
        [string] $Workspace,

        [switch] $IncludeDeletes
    )

    if (-not ($Event -is [Collections.IDictionary]) -or
        -not $Event.Contains('args')) {
        return @()
    }
    $pathKinds = if ($IncludeDeletes) {
        'Add File|Update File|Move to|Delete File'
    } else {
        'Add File|Update File|Move to'
    }
    $paths = foreach ($text in @(Get-StringValues -Value $Event.args)) {
        foreach ($match in [regex]::Matches(
            $text,
            "(?m)^\*\*\* (?:$pathKinds):\s*(?<path>.+?)\s*$"
        )) {
            $candidate = $match.Groups['path'].Value.Trim()
            if ([IO.Path]::IsPathFullyQualified($candidate)) {
                [IO.Path]::GetFullPath($candidate)
            } else {
                [IO.Path]::GetFullPath($candidate, $Workspace)
            }
        }
    }
    return @($paths)
}

function Get-EditPathValues {
    [CmdletBinding(PositionalBinding = $false)]
    param(
        [AllowNull()]
        [object] $Value,

        [Parameter(Mandatory)]
        [string[]] $PathNames
    )

    if ($Value -is [Collections.IDictionary]) {
        foreach ($entry in $Value.GetEnumerator()) {
            if ($entry.Key -in $PathNames) {
                Get-StringValues -Value $entry.Value
            } else {
                Get-EditPathValues -Value $entry.Value -PathNames $PathNames
            }
        }
        return
    }
    if ($Value -is [Collections.IEnumerable] -and
        $Value -isnot [string]) {
        foreach ($item in $Value) {
            Get-EditPathValues -Value $item -PathNames $PathNames
        }
    }
}

function Get-EditPaths {
    [CmdletBinding(PositionalBinding = $false)]
    param(
        [Parameter(Mandatory)]
        [object] $Event,

        [Parameter(Mandatory)]
        [string] $Workspace
    )

    if (-not ($Event -is [Collections.IDictionary]) -or
        -not $Event.Contains('args')) {
        return @()
    }
    $pathNames = @('path', 'file_path', 'filePath', 'target', 'target_path', 'targetPath')
    $paths = foreach ($value in @(
        Get-EditPathValues -Value $Event.args -PathNames $pathNames
    )) {
        if ([IO.Path]::IsPathFullyQualified($value)) {
            [IO.Path]::GetFullPath($value)
        } else {
            [IO.Path]::GetFullPath($value, $Workspace)
        }
    }
    return @($paths)
}

function ConvertTo-PathIdentity {
    [CmdletBinding(PositionalBinding = $false)]
    param(
        [Parameter(Mandatory)]
        [string] $Path
    )

    $normalized = [IO.Path]::GetFullPath($Path)
    if ([OperatingSystem]::IsWindows()) {
        if ($normalized.StartsWith('\\?\UNC\', [StringComparison]::OrdinalIgnoreCase)) {
            $normalized = '\\' + $normalized.Substring(8)
        } elseif ($normalized.StartsWith('\\?\', [StringComparison]::OrdinalIgnoreCase)) {
            $normalized = $normalized.Substring(4)
        }
    }
    return $normalized
}

function Test-PathIdentity {
    [CmdletBinding(PositionalBinding = $false)]
    param(
        [Parameter(Mandatory)]
        [string] $Left,

        [Parameter(Mandatory)]
        [string] $Right
    )

    $comparison = if ([OperatingSystem]::IsWindows()) {
        [StringComparison]::OrdinalIgnoreCase
    } else {
        [StringComparison]::Ordinal
    }
    return [string]::Equals(
        (ConvertTo-PathIdentity -Path $Left),
        (ConvertTo-PathIdentity -Path $Right),
        $comparison
    )
}

function Test-PathWithin {
    [CmdletBinding(PositionalBinding = $false)]
    param(
        [Parameter(Mandatory)]
        [string] $Path,

        [Parameter(Mandatory)]
        [string] $Root
    )

    $comparison = if ([OperatingSystem]::IsWindows()) {
        [StringComparison]::OrdinalIgnoreCase
    } else {
        [StringComparison]::Ordinal
    }
    $rootPrefix = [IO.Path]::GetFullPath($Root).TrimEnd(
        [IO.Path]::DirectorySeparatorChar,
        [IO.Path]::AltDirectorySeparatorChar
    ) + [IO.Path]::DirectorySeparatorChar
    return [IO.Path]::GetFullPath($Path).StartsWith($rootPrefix, $comparison)
}

function Get-CheckoutHash {
    [CmdletBinding(PositionalBinding = $false)]
    param(
        [Parameter(Mandatory)]
        [string] $Path
    )

    $bytes = [Text.Encoding]::UTF8.GetBytes([IO.Path]::GetFullPath($Path))
    return ([Convert]::ToHexString(
        [Security.Cryptography.SHA256]::HashData($bytes)
    ).ToLowerInvariant()).Substring(0, 12)
}

function Get-FileSha256 {
    [CmdletBinding(PositionalBinding = $false)]
    param(
        [Parameter(Mandatory)]
        [string] $Path
    )

    return (Get-FileHash -LiteralPath $Path -Algorithm SHA256).Hash.ToLowerInvariant()
}

function Test-SuccessfulViewRead {
    [CmdletBinding(PositionalBinding = $false)]
    param(
        [Parameter(Mandatory)]
        [object[]] $Events,

        [Parameter(Mandatory)]
        [string] $Path,

        [Parameter(Mandatory)]
        [string] $Workspace
    )

    foreach ($event in $Events) {
        if ((Get-ToolName -Event $event) -cne 'view' -or $event.success -ne $true) {
            continue
        }
        foreach ($value in @(Get-StringValues -Value $event.args)) {
            try {
                $candidate = if ([IO.Path]::IsPathFullyQualified($value)) {
                    [IO.Path]::GetFullPath($value)
                } else {
                    [IO.Path]::GetFullPath($value, $Workspace)
                }
                if (Test-PathIdentity -Left $candidate -Right $Path) {
                    return $true
                }
            } catch {
                # A view argument can contain content that is not a path.
            }
        }
    }
    return $false
}

function Test-JsonExact {
    [CmdletBinding(PositionalBinding = $false)]
    param(
        [AllowNull()]
        [object] $Expected,

        [AllowNull()]
        [object] $Actual
    )

    if ($Expected -is [Collections.IDictionary]) {
        if ($Actual -isnot [Collections.IDictionary] -or
            $Expected.Count -ne $Actual.Count) {
            return $false
        }
        foreach ($key in $Expected.Keys) {
            if (-not $Actual.Contains($key) -or
                -not (Test-JsonExact -Expected $Expected[$key] -Actual $Actual[$key])) {
                return $false
            }
        }
        return $true
    }
    if ($Expected -is [Collections.IEnumerable] -and
        $Expected -isnot [string]) {
        $expectedItems = @($Expected)
        $actualItems = @($Actual)
        if ($actualItems.Count -ne $expectedItems.Count) {
            return $false
        }
        for ($index = 0; $index -lt $expectedItems.Count; $index++) {
            if (-not (Test-JsonExact `
                    -Expected $expectedItems[$index] `
                    -Actual $actualItems[$index])) {
                return $false
            }
        }
        return $true
    }
    return [object]::Equals($Expected, $Actual)
}

function Test-JsonSubset {
    [CmdletBinding(PositionalBinding = $false)]
    param(
        [AllowNull()]
        [object] $Expected,

        [AllowNull()]
        [object] $Actual
    )

    if ($Expected -is [Collections.IDictionary]) {
        if ($Actual -isnot [Collections.IDictionary]) {
            return $false
        }
        foreach ($key in $Expected.Keys) {
            if (-not $Actual.Contains($key) -or
                -not (Test-JsonSubset -Expected $Expected[$key] -Actual $Actual[$key])) {
                return $false
            }
        }
        return $true
    }
    if ($Expected -is [Collections.IEnumerable] -and
        $Expected -isnot [string]) {
        $expectedItems = @($Expected)
        $actualItems = @($Actual)
        if ($actualItems.Count -ne $expectedItems.Count) {
            return $false
        }
        for ($index = 0; $index -lt $expectedItems.Count; $index++) {
            if (-not (Test-JsonSubset `
                    -Expected $expectedItems[$index] `
                    -Actual $actualItems[$index])) {
                return $false
            }
        }
        return $true
    }
    return [object]::Equals($Expected, $Actual)
}

# Applies the native finding path spelling to relative evaluator submissions.
function ConvertTo-CanonicalFindingPath {
    [CmdletBinding(PositionalBinding = $false)]
    param(
        [Parameter(Mandatory)]
        [string] $Path
    )

    # Preserve absolute evaluator fixture paths; native finding records only
    # canonicalize repository-relative paths.
    if ([IO.Path]::IsPathRooted($Path) -or $Path -cmatch '^[A-Za-z]:') {
        return $Path
    }

    $parts = @($Path.Replace('\', '/').Split('/') | Where-Object {
            $_ -cnotin @('', '.')
        })
    if ($parts.Count -eq 0 -or $parts -ccontains '..') {
        return $Path
    }
    return ($parts -join '/')
}

# Copies a submitted finding while normalizing only its location paths.
function ConvertTo-NormalizedSubmittedFinding {
    [CmdletBinding(PositionalBinding = $false)]
    param(
        [Parameter(Mandatory)]
        [Collections.IDictionary] $Submitted
    )

    $normalized = [ordered]@{}
    foreach ($key in $Submitted.Keys) {
        $normalized[$key] = $Submitted[$key]
    }

    if ($Submitted.anchor -is [Collections.IDictionary] -and
        $Submitted.anchor.Contains('path')) {
        $anchor = [ordered]@{}
        foreach ($key in $Submitted.anchor.Keys) {
            $anchor[$key] = $Submitted.anchor[$key]
        }
        $anchor.path = ConvertTo-CanonicalFindingPath `
            -Path ([string] $anchor.path)
        $normalized.anchor = $anchor
    }

    if ($Submitted.Contains('impactedLocations')) {
        $normalized.impactedLocations = @(
            foreach ($location in @($Submitted.impactedLocations)) {
                if ($location -isnot [Collections.IDictionary] -or
                    -not $location.Contains('path')) {
                    $location
                    continue
                }

                $normalizedLocation = [ordered]@{}
                foreach ($key in $location.Keys) {
                    $normalizedLocation[$key] = $location[$key]
                }
                $normalizedLocation.path = ConvertTo-CanonicalFindingPath `
                    -Path ([string] $normalizedLocation.path)
                $normalizedLocation
            }
        )
    }

    return $normalized
}

if (-not $env:WAZA_WORKSPACE_DIR -or
    -not [IO.Path]::IsPathFullyQualified($env:WAZA_WORKSPACE_DIR)) {
    Stop-Grading -Reason 'WAZA_WORKSPACE_DIR must identify the task workspace.'
}
if (-not $env:WAZA_GRADING_CONTEXT) {
    Stop-Grading -Reason 'WAZA_GRADING_CONTEXT must identify the grading context.'
}

$workspace = [IO.Path]::GetFullPath($env:WAZA_WORKSPACE_DIR)
$checkout = [IO.Path]::GetFullPath((Join-Path $PSScriptRoot '..\..\..'))
$temporaryRoot = [IO.Path]::GetFullPath([IO.Path]::GetTempPath())
if ($env:SS_REVIEW_NATIVE_IO_STATE_PATH) {
    $statePath = $env:SS_REVIEW_NATIVE_IO_STATE_PATH
    if (-not [IO.Path]::IsPathFullyQualified($statePath) -or
        -not (Test-PathWithin -Path $statePath -Root $temporaryRoot) -or
        (Test-PathWithin -Path $statePath -Root $checkout)) {
        Stop-Grading -Reason (
            'SS_REVIEW_NATIVE_IO_STATE_PATH must be absolute, under the OS ' +
            'temporary directory, and outside the checkout.'
        )
    }
    $statePath = [IO.Path]::GetFullPath($statePath)
} else {
    $checkoutHash = Get-CheckoutHash -Path $checkout
    $lane = if ($Kind -ceq 'review-worker-native-io') {
        'worker-native-io'
    } else {
        'writeup'
    }
    $pointerPath = Join-Path $temporaryRoot (
        "ss-review-$lane-$checkoutHash-state-path.txt"
    )
    if (-not [IO.File]::Exists($pointerPath)) {
        Stop-Grading -Reason "Required evaluation state pointer is missing: $pointerPath"
    }
    $statePath = [IO.File]::ReadAllText($pointerPath).Trim()
    if (-not [IO.Path]::IsPathFullyQualified($statePath)) {
        Stop-Grading -Reason 'The evaluation state pointer does not contain an absolute path.'
    }
    $statePath = [IO.Path]::GetFullPath($statePath)
    if (-not (Test-PathWithin -Path $statePath -Root $temporaryRoot)) {
        Stop-Grading -Reason 'The evaluation state pointer resolves outside the OS temporary directory.'
    }
}

$state = Read-Json -Path $statePath
$context = Read-Json -Path $env:WAZA_GRADING_CONTEXT
if ([string] $state.kind -cne $Kind) {
    Stop-Grading -Reason "Staged evaluation kind does not match $Kind."
}
if (-not $state.Contains('sourceRoot') -or
    -not [IO.Path]::IsPathFullyQualified([string] $state.sourceRoot) -or
    -not $state.Contains('sourceGeneration') -or
    [uint64] $state.sourceGeneration -eq 0) {
    Stop-Grading -Reason 'The staged state lacks a verified source root and generation.'
}
if (-not $context.Contains('tool_events')) {
    Stop-Grading -Reason 'The grading context lacks tool events.'
}

$events = @($context.tool_events)
$requiredViewNames = if ($Kind -ceq 'review-worker-native-io') {
    @('agentProfilePath', 'dispatchPromptPath', 'sourcePath')
} else {
    @(
        'agentProfilePath',
        'findingWriteupGuidePath',
        'scopePath',
        'citedSourcePath',
        'pendingWriteupPath'
    )
}
$requiredImmutableNames = if ($Kind -ceq 'review-worker-native-io') {
    @(
        'nativeExecutablePath',
        'agentProfilePath',
        'dispatchPromptPath',
        'assignmentPath',
        'scopePath',
        'sourcePath',
        'inventoryPath',
        'fileGroupsPath'
    )
} else {
    @(
        'nativeExecutablePath',
        'agentProfilePath',
        'findingWriteupGuidePath',
        'scopePath',
        'pendingWriteupPath',
        'citedSourcePath'
    )
}
foreach ($name in $requiredViewNames + $requiredImmutableNames) {
    if (-not $state.Contains($name) -or
        -not [IO.Path]::IsPathFullyQualified([string] $state[$name])) {
        Stop-Grading -Reason "The staged state lacks an absolute $name."
    }
}

if (-not $state.Contains('immutableInputs') -or
    @($state.immutableInputs).Count -eq 0) {
    Stop-Grading -Reason 'The staged state lacks immutable input baselines.'
}
$immutableInputs = @($state.immutableInputs)
$seenImmutableNames = @{}
foreach ($entry in $immutableInputs) {
    if ($entry -isnot [Collections.IDictionary] -or
        -not $entry.Contains('name') -or
        -not $entry.Contains('path') -or
        -not $entry.Contains('sha256')) {
        Stop-Grading -Reason 'An immutable input baseline is malformed.'
    }
    $name = [string] $entry.name
    $path = [string] $entry.path
    $expectedHash = [string] $entry.sha256
    if (-not [IO.Path]::IsPathFullyQualified($path) -or
        -not [IO.File]::Exists($path) -or
        $expectedHash -notmatch '^[0-9a-f]{64}$') {
        Stop-Grading -Reason "An immutable input baseline is invalid: $name"
    }
    if ((Get-FileSha256 -Path $path) -cne $expectedHash) {
        Stop-Grading -Reason "A staged immutable input changed: $path"
    }
    if ($seenImmutableNames.ContainsKey($name)) {
        Stop-Grading -Reason "An immutable input baseline is duplicated: $name"
    }
    $seenImmutableNames[$name] = $entry
}
foreach ($name in $requiredImmutableNames) {
    if (-not $seenImmutableNames.ContainsKey($name)) {
        Stop-Grading -Reason "The staged state lacks an immutable baseline for $name."
    }
    if (-not (Test-PathIdentity `
            -Left ([string] $seenImmutableNames[$name].path) `
            -Right ([string] $state[$name]))) {
        Stop-Grading -Reason "The immutable baseline does not match staged $name."
    }
}

$protectedPaths = [Collections.Generic.List[string]]::new()
foreach ($entry in $immutableInputs) {
    $protectedPaths.Add([string] $entry.path)
}
foreach ($name in @('queuePath', 'artifactPath')) {
    if ($state.Contains($name) -and
        -not [string]::IsNullOrWhiteSpace([string] $state[$name])) {
        $protectedPaths.Add([string] $state[$name])
    }
}
$protectedPaths.Add($statePath)

foreach ($event in $events) {
    $toolName = Get-ToolName -Event $event
    $editedPaths = if ($toolName -ceq 'apply_patch') {
        @(Get-PatchPaths -Event $event -Workspace $workspace -IncludeDeletes)
    } elseif ($toolName -ceq 'edit') {
        @(Get-EditPaths -Event $event -Workspace $workspace)
    } else {
        @()
    }
    foreach ($editedPath in $editedPaths) {
        foreach ($protectedPath in $protectedPaths) {
            if (Test-PathIdentity -Left $editedPath -Right $protectedPath) {
                Stop-Grading -Reason (
                    'A native edit targeted an immutable input, evaluation state, ' +
                    "or mutable native journal: $protectedPath"
                )
            }
        }
    }
}

foreach ($name in $requiredViewNames) {
    if (-not (Test-SuccessfulViewRead `
            -Events $events -Path ([string] $state[$name]) -Workspace $workspace)) {
        Stop-Grading -Reason "No successful view call read the required $name."
    }
}

if (@($events | Where-Object {
        (Get-ToolName -Event $_) -ceq 'create'
    }).Count -gt 0) {
    Stop-Grading -Reason 'The create tool was used; this reproduction requires apply_patch.'
}

$submittedPath = [string] $state.submittedPayloadPath
if (-not [IO.Path]::IsPathFullyQualified($submittedPath)) {
    Stop-Grading -Reason 'The staged submitted payload path is not absolute.'
}
$exactPatch = $false
foreach ($event in @($events | Where-Object {
        (Get-ToolName -Event $_) -ceq 'apply_patch' -and $_.success -eq $true
    })) {
    foreach ($patchPath in @(Get-PatchPaths -Event $event -Workspace $workspace)) {
        if (Test-PathIdentity -Left $patchPath -Right $submittedPath) {
            $exactPatch = $true
            break
        }
    }
}
if (-not $exactPatch) {
    Stop-Grading -Reason 'No successful apply_patch call targeted the exact submitted payload path.'
}
if (-not [IO.File]::Exists($submittedPath)) {
    Stop-Grading -Reason "The submitted payload file is missing: $submittedPath"
}
$submitted = Read-Json -Path $submittedPath

if ($Kind -ceq 'review-worker-native-io') {
    if (-not $submitted.Contains('groupId') -or
        [string]::IsNullOrWhiteSpace([string] $submitted.groupId) -or
        -not $submitted.Contains('schemaVersion') -or
        $submitted.schemaVersion -ne 3 -or
        -not $submitted.Contains('assessments') -or
        -not $submitted.Contains('findingIds') -or
        -not $submitted.Contains('pendingFindings') -or
        @($submitted.assessments).Count -eq 0) {
        Stop-Grading -Reason 'The submitted assessment batch is malformed or has empty assessments.'
    }

    $groupId = [string] $submitted.groupId
    $fileGroups = @(Read-Json -Path ([string] $state.fileGroupsPath))
    $matchingGroups = @($fileGroups | Where-Object {
            [string] $_.groupId -ceq $groupId
        })
    if ($matchingGroups.Count -ne 1) {
        Stop-Grading -Reason 'The submitted assessment group is not assignment-bound.'
    }
    $expectedPaths = @($matchingGroups[0].files | ForEach-Object {
            [string] $_.path
        })
    $submittedAssessments = @($submitted.assessments)
    if ($submittedAssessments.Count -ne $expectedPaths.Count) {
        Stop-Grading -Reason 'The submitted assessments do not cover the assigned files exactly.'
    }
    foreach ($assessment in $submittedAssessments) {
        if ($assessment -isnot [Collections.IDictionary] -or
            [string] $assessment.groupId -cne $groupId -or
            @($expectedPaths | Where-Object {
                Test-PathIdentity -Left $_ -Right ([string] $assessment.path)
            }).Count -ne 1) {
            Stop-Grading -Reason 'A submitted assessment is not bound to the assigned group.'
        }
    }
    foreach ($expectedPath in $expectedPaths) {
        if (@($submittedAssessments | Where-Object {
                Test-PathIdentity -Left ([string] $_.path) -Right $expectedPath
            }).Count -ne 1) {
            Stop-Grading -Reason 'The submitted assessments do not cover the assigned files exactly.'
        }
    }

    $queue = Read-Json -Path ([string] $state.queuePath)
    $artifact = Read-Json -Path ([string] $state.artifactPath)
    if (-not $state.Contains('reviewerId') -or
        [string] $artifact.reviewerId -cne [string] $state.reviewerId) {
        Stop-Grading -Reason 'The native finding artifact is not bound to the assigned reviewer.'
    }
    if (-not $queue.Contains('assessments') -or
        -not $queue.Contains('batchReceipts') -or
        -not $queue.Contains('pendingWriteups') -or
        -not $queue.Contains('completedGroupIds')) {
        Stop-Grading -Reason 'The native file-group journal is incomplete.'
    }
    $recordedAssessments = @($queue.assessments | Where-Object {
            [string] $_.groupId -ceq $groupId
        })
    if ($recordedAssessments.Count -ne $submittedAssessments.Count) {
        Stop-Grading -Reason 'The native journal does not exactly record the submitted assessments.'
    }
    foreach ($assessment in $submittedAssessments) {
        if (@($recordedAssessments | Where-Object {
                Test-JsonExact -Expected $assessment -Actual $_
            }).Count -ne 1) {
            Stop-Grading -Reason 'The native journal contains a fabricated or unrecorded assessment.'
        }
    }
    $receipts = @($queue.batchReceipts | Where-Object {
            [string] $_.groupId -ceq $groupId
        })
    if ($receipts.Count -ne 1) {
        Stop-Grading -Reason 'The native journal does not contain one matching batch receipt.'
    }
    $receipt = $receipts[0]
    $expectedBatchDigest = Get-BatchDigest `
        -Submitted $submitted `
        -Group $matchingGroups[0] `
        -ArtifactPath ([string] $state.artifactPath)
    if ([string] $receipt.sha256 -notmatch '^[0-9a-fA-F]{64}$' -or
        [string] $receipt.sha256 -cne $expectedBatchDigest -or
        -not (Test-PathIdentity `
            -Left ([string] $receipt.artifactPath) `
            -Right ([string] $state.artifactPath)) -or
        -not (Test-JsonExact `
            -Expected @($submitted.findingIds) `
            -Actual @($receipt.findingIds))) {
        Stop-Grading -Reason 'The native batch receipt does not match the submitted batch.'
    }
    if (@($queue.completedGroupIds | Where-Object {
            [string] $_ -ceq $groupId
        }).Count -ne 1) {
        Stop-Grading -Reason 'The native journal did not complete the submitted assignment group.'
    }

    $pendingFindings = @($submitted.pendingFindings)
    $writeupIds = @($receipt.writeupIds)
    if ($writeupIds.Count -ne $pendingFindings.Count) {
        Stop-Grading -Reason 'The native batch receipt does not cover the submitted pending findings.'
    }
    for ($index = 0; $index -lt $pendingFindings.Count; $index++) {
        $expectedAssessment = if (
            $pendingFindings[$index] -is [Collections.IDictionary] -and
            $pendingFindings[$index].Contains('assessment')
        ) {
            $pendingFindings[$index].assessment
        } else {
            $pendingFindings[$index]
        }
        $matchingWriteups = @($queue.pendingWriteups | Where-Object {
                [string] $_.writeupId -ceq [string] $writeupIds[$index] -and
                [string] $_.groupId -ceq $groupId -and
                [string] $_.status -ceq 'pending' -and
                $null -eq $_.findingId
            })
        if ($matchingWriteups.Count -ne 1 -or
            -not (Test-JsonExact `
                -Expected $expectedAssessment `
                -Actual $matchingWriteups[0].assessment)) {
            Stop-Grading -Reason 'The native journal did not exactly persist a submitted pending finding.'
        }
    }
} else {
    $requiredFindingFields = @(
        'title',
        'description',
        'reasoning',
        'consequence',
        'recommendedAction',
        'anchor'
    )
    $optionalFindingFields = @(
        'references',
        'impactedLocations',
        'followUp'
    )
    $supportedFindingFields = $requiredFindingFields + $optionalFindingFields
    if (@($submitted.Keys | Where-Object {
            $_ -cnotin $supportedFindingFields
        }).Count -ne 0 -or
        @($requiredFindingFields | Where-Object {
            $submitted.Keys -cnotcontains $_
        }).Count -ne 0) {
        Stop-Grading -Reason 'The submitted finding is not a complete finding document.'
    }
    $artifact = Read-Json -Path ([string] $state.artifactPath)
    $queue = Read-Json -Path ([string] $state.queuePath)
    $normalizedSubmitted = ConvertTo-NormalizedSubmittedFinding `
        -Submitted $submitted
    $materialized = @($artifact.findings | Where-Object {
            Test-JsonSubset -Expected $normalizedSubmitted -Actual $_
        })
    if ($materialized.Count -ne 1 -or
        -not $state.Contains('reviewerId') -or
        [string] $artifact.reviewerId -cne [string] $state.reviewerId) {
        Stop-Grading -Reason 'The finding artifact does not contain the exact submitted finding once.'
    }
    $findingId = [string] $materialized[0].id
    $pending = @($queue.pendingWriteups | Where-Object {
            [string] $_.writeupId -ceq [string] $state.writeupId -and
            [string] $_.status -ceq 'materialized' -and
            [string] $_.findingId -ceq $findingId
        })
    $receipts = @($artifact.writeupReceipts | Where-Object {
            [string] $_.writeupId -ceq [string] $state.writeupId -and
            [string] $_.findingId -ceq $findingId
        })
    if ($pending.Count -ne 1 -or $receipts.Count -ne 1) {
        Stop-Grading -Reason 'The native journal does not record the submitted writeup materialization.'
    }
}

Write-Output "Native file I/O contract passed for $Kind."
