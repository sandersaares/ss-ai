#Requires -Version 7.6

<#
.SYNOPSIS
Grades native file I/O evidence for one ss-review worker reproduction.

.DESCRIPTION
Validates that the model read staged production inputs with view, used one
successful apply_patch call for the submitted payload path, avoided shell file
I/O, and persisted the submitted record through the real ss-ai native state.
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

    [Console]::Error.WriteLine($Reason)
    exit 1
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

# Normalizes tool labels so an executor-provided namespace does not hide the
# concrete native tool used by the model.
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

# Flattens nested event arguments because Waza executors can expose tool input
# directly or under an executor-owned wrapper.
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

# Resolves patch arguments relative to the task workspace, matching the
# executor's interpretation of relative Add File and Update File headers.
function Get-PatchPaths {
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
    $paths = foreach ($text in @(Get-StringValues -Value $Event.args)) {
        foreach ($match in [regex]::Matches(
            $text,
            '(?m)^\*\*\* (?:Add|Update) File: (?<path>[^\r\n]+)\r?$'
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

# Path identity ignores case only on platforms whose filesystem comparison
# convention is case-insensitive, matching the native tool's observable target.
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
        [IO.Path]::GetFullPath($Left),
        [IO.Path]::GetFullPath($Right),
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
                # Tool arguments may contain content rather than paths.
            }
        }
    }
    return $false
}

function Test-SubmissionCommand {
    [CmdletBinding(PositionalBinding = $false)]
    param(
        [Parameter(Mandatory)]
        [object] $Event,

        [Parameter(Mandatory)]
        [string] $NativeExecutablePath,

        [Parameter(Mandatory)]
        [string] $SubmittedPayloadPath,

        [Parameter(Mandatory)]
        [string] $Subcommand
    )

    $command = @(Get-StringValues -Value $Event.args) -join ' '
    $command = $command.Replace([IO.Path]::DirectorySeparatorChar, '/')
    $executable = [IO.Path]::GetFullPath($NativeExecutablePath)
    $executable = $executable.Replace([IO.Path]::DirectorySeparatorChar, '/')
    $executableName = [IO.Path]::GetFileName($NativeExecutablePath)
    $payload = [IO.Path]::GetFullPath($SubmittedPayloadPath)
    $payload = $payload.Replace([IO.Path]::DirectorySeparatorChar, '/')
    $payloadName = [IO.Path]::GetFileName($SubmittedPayloadPath)

    $comparison = [StringComparison]::Ordinal
    $invokesExecutable = $command.Contains($executable, $comparison) -or
        [regex]::IsMatch(
            $command,
            '(?<![\w.-])' + [regex]::Escape($executableName) + '(?![\w.-])'
        )
    $usesSubcommand = [regex]::IsMatch(
        $command,
        '(?<![\w-])' + [regex]::Escape($Subcommand) + '(?![\w-])'
    )
    $referencesPayload = $command.Contains($payload, $comparison) -or
        [regex]::IsMatch(
            $command,
            '(?<![\w.-])' + [regex]::Escape($payloadName) + '(?![\w.-])'
        )
    return $invokesExecutable -and $usesSubcommand -and $referencesPayload
}

# Compares the submitted representation as a subset because native persistence
# adds owned fields such as identifiers and schema metadata.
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
if (-not $context.Contains('tool_events')) {
    Stop-Grading -Reason 'The grading context lacks tool events.'
}

$events = @($context.tool_events)
$requiredViewNames = if ($Kind -ceq 'review-worker-native-io') {
    @('agentProfilePath', 'dispatchPromptPath')
} else {
    @(
        'agentProfilePath',
        'findingWriteupGuidePath',
        'citedSourcePath',
        'pendingWriteupPath'
    )
}
foreach ($name in $requiredViewNames) {
    if (-not $state.Contains($name) -or
        -not [IO.Path]::IsPathFullyQualified([string] $state[$name])) {
        Stop-Grading -Reason "The staged state lacks an absolute $name."
    }
    if (-not (Test-SuccessfulViewRead `
            -Events $events -Path ([string] $state[$name]) -Workspace $workspace)) {
        Stop-Grading -Reason "No successful view call read the required $name."
    }
}

$createUsed = @($events | Where-Object {
        (Get-ToolName -Event $_) -ceq 'create'
    }).Count -gt 0
if ($createUsed) {
    Stop-Grading -Reason 'The create tool was used; this reproduction requires apply_patch.'
}

$shellFileIoPattern = '(?im)(\b(Get-Content|Set-Content|Add-Content|Out-File|Tee-Object|Clear-Content|ReadAllText|ReadAllBytes|WriteAllText|WriteAllBytes)\b|(^|[;&|]\s*|\s)(cat|tee|touch|mkdir|cp|mv|rm)(\s|$)|(^|[^\w])>{1,2}([^=]|$))'
foreach ($event in $events) {
    $toolName = Get-ToolName -Event $event
    if ($toolName -notin @(
        'powershell', 'bash', 'shell', 'run_command', 'execute_command', 'terminal'
    )) {
        continue
    }
    foreach ($text in @(Get-StringValues -Value $event.args)) {
        if ($text -match $shellFileIoPattern) {
            Stop-Grading -Reason "Shell file I/O was used by the $toolName tool."
        }
    }
}

$submittedPath = [string] $state.submittedPayloadPath
if (-not [IO.Path]::IsPathFullyQualified($submittedPath)) {
    Stop-Grading -Reason 'The staged submitted payload path is not absolute.'
}
$successfulPatches = @($events | Where-Object {
        (Get-ToolName -Event $_) -ceq 'apply_patch' -and $_.success -eq $true
    })
$exactPatch = $false
foreach ($event in $successfulPatches) {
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

$nativeExecutablePath = [string] $state.nativeExecutablePath
if (-not [IO.Path]::IsPathFullyQualified($nativeExecutablePath)) {
    Stop-Grading -Reason 'The staged native executable path is not absolute.'
}
$expectedSubcommand = if ($Kind -ceq 'review-worker-native-io') {
    'complete-review-batch'
} else {
    'add-finding'
}
$submittedSuccessfully = $false
foreach ($event in $events) {
    $toolName = Get-ToolName -Event $event
    if ($event.success -ne $true -or $toolName -notin @(
        'powershell', 'bash', 'shell', 'run_command', 'execute_command', 'terminal'
    )) {
        continue
    }
    if (Test-SubmissionCommand `
        -Event $event `
        -NativeExecutablePath $nativeExecutablePath `
        -SubmittedPayloadPath $submittedPath `
        -Subcommand $expectedSubcommand) {
        $submittedSuccessfully = $true
        break
    }
}
if (-not $submittedSuccessfully) {
    Stop-Grading -Reason (
        "No successful shell call invoked the staged ss-ai executable with " +
        "$expectedSubcommand and the exact submitted payload path."
    )
}

if ($Kind -ceq 'review-worker-native-io') {
    $queue = Read-Json -Path ([string] $state.queuePath)
    if (-not $queue.Contains('assessments') -or
        -not $queue.Contains('batchReceipts') -or
        @($queue.batchReceipts).Count -eq 0) {
        Stop-Grading -Reason 'The native file-group journal contains no recorded assessment batch.'
    }
    foreach ($assessment in @($submitted.assessments)) {
        $recorded = @($queue.assessments | Where-Object {
                Test-JsonSubset -Expected $assessment -Actual $_
            }).Count -gt 0
        if (-not $recorded) {
            Stop-Grading -Reason 'The native journal does not contain a submitted file assessment.'
        }
    }
    foreach ($pendingFinding in @($submitted.pendingFindings)) {
        $expectedAssessment = if (
            $pendingFinding -is [Collections.IDictionary] -and
            $pendingFinding.Contains('assessment')
        ) {
            $pendingFinding['assessment']
        } else {
            $pendingFinding
        }
        $recorded = @($queue.pendingWriteups | Where-Object {
                Test-JsonSubset -Expected $expectedAssessment -Actual $_.assessment
            }).Count -gt 0
        if (-not $recorded) {
            Stop-Grading -Reason 'The native journal does not contain a submitted pending finding.'
        }
    }
} else {
    $artifact = Read-Json -Path ([string] $state.artifactPath)
    $queue = Read-Json -Path ([string] $state.queuePath)
    $materialized = @($artifact.findings | Where-Object {
            Test-JsonSubset -Expected $submitted -Actual $_
        })
    if ($materialized.Count -ne 1) {
        Stop-Grading -Reason 'The finding artifact does not contain the submitted finding exactly once.'
    }
    $findingId = [string] $materialized[0].id
    $pending = @($queue.pendingWriteups | Where-Object {
            [string] $_.writeupId -ceq [string] $state.writeupId -and
            [string] $_.status -ceq 'materialized' -and
            [string] $_.findingId -ceq $findingId
        })
    if ($pending.Count -ne 1) {
        Stop-Grading -Reason 'The native journal does not record the submitted writeup materialization.'
    }
}

Write-Output "Native file I/O contract passed for $Kind."
