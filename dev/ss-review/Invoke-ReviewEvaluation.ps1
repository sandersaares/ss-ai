#Requires -Version 7.6

<#
.SYNOPSIS
Runs one ss-review Waza workflow task from the active checkout.

.DESCRIPTION
The runner starts Waza without a shell, pins its working directory to the
checkout root, and isolates the custom-instruction environment entry from
personal user configuration in the child process. The parent process environment
is not modified.

An explicitly supplied instruction directory must already exist under the
operating system temporary directory or the ss-review evaluation fixture root.
This is suitable for test-owned instructions, not for personal instruction
discovery.

Waza and the Copilot SDK may read configuration through mechanisms other than
COPILOT_CUSTOM_INSTRUCTIONS_DIRS. Clearing that variable therefore does not
prove that the complete model context is isolated.

Use KeepWorkspace to retain Waza's task workspace for re-grading without
another model run. The caller is responsible for removing that workspace.
#>

[CmdletBinding(PositionalBinding = $false)]
param(
    [Parameter(Mandatory)]
    [string] $WorkflowSpec,

    [Parameter(Mandatory)]
    [string] $Task,

    [Parameter(Mandatory)]
    [string] $Model,

    [Parameter(Mandatory)]
    [string] $OutputDirectory,

    [string] $InstructionDirectory,

    [switch] $KeepWorkspace,

    [ValidateNotNullOrEmpty()]
    [string[]] $WazaCommand = @('waza')
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $true

# Determines containment through a relative path comparison so callers cannot select a root
# by spelling a parent traversal in an otherwise valid-looking path.
function Test-PathWithinRoot {
    [CmdletBinding(PositionalBinding = $false)]
    param(
        [Parameter(Mandatory)]
        [string] $Path,

        [Parameter(Mandatory)]
        [string] $Root
    )

    $relative = [IO.Path]::GetRelativePath($Root, $Path)
    -not [IO.Path]::IsPathFullyQualified($relative) -and
        $relative -cnotmatch '^\.\.([\\/]|$)'
}

# Resolves all relative runner inputs against the checkout, matching the fixed Waza CWD.
# Normalizes Windows-style backslashes so documented relative paths work on Linux/macOS too.
function Resolve-CheckoutPath {
    [CmdletBinding(PositionalBinding = $false)]
    param(
        [Parameter(Mandatory)]
        [AllowEmptyString()]
        [string] $Path
    )

    $separator = [IO.Path]::DirectorySeparatorChar
    $normalized = $Path.Replace('\', $separator).Replace('/', $separator)
    [IO.Path]::GetFullPath($normalized, $script:CheckoutRoot)
}

# Rejects selected paths that cross symbolic links or junctions so configured inputs are not
# silently redirected outside their permitted lexical roots. This is input validation, not a
# security boundary against concurrent filesystem replacement.
function Test-PathHasReparseComponent {
    [CmdletBinding(PositionalBinding = $false)]
    param(
        [Parameter(Mandatory)]
        [string] $Path,

        [Parameter(Mandatory)]
        [string] $Root
    )

    if (-not (Test-PathWithinRoot -Path $Path -Root $Root)) {
        throw "Path is outside the permitted root: $Path"
    }

    $relative = [IO.Path]::GetRelativePath($Root, $Path)
    if ($relative -eq '.') { return $false }

    $current = $Root
    foreach ($component in $relative -split '[\\/]') {
        $current = Join-Path $current $component
        $item = Get-Item -LiteralPath $current -Force -ErrorAction Stop
        if (($item.Attributes -band [IO.FileAttributes]::ReparsePoint) -ne 0) {
            return $true
        }
    }

    $false
}

$script:CheckoutRoot = [IO.Path]::GetFullPath(
    (Join-Path $PSScriptRoot '..\..')
)
$evaluationRoot = Join-Path $script:CheckoutRoot 'evals\ss-review'
$fixtureRoot = Join-Path $evaluationRoot 'fixtures'
$temporaryRoot = [IO.Path]::GetFullPath([IO.Path]::GetTempPath())

if (-not (Test-Path -LiteralPath $evaluationRoot -PathType Container) -or
    -not (Test-Path -LiteralPath $fixtureRoot -PathType Container)) {
    throw "The ss-review evaluation roots could not be resolved under $($script:CheckoutRoot)."
}

if ([string]::IsNullOrWhiteSpace($Task)) {
    throw 'Task must identify one workflow task.'
}
if ($Task -match '[*?\[\]{}]') {
    throw 'Task must identify one exact task and cannot contain glob syntax.'
}
if ([string]::IsNullOrWhiteSpace($Model)) {
    throw 'Model must identify an explicitly selected model.'
}
if ([string]::IsNullOrWhiteSpace($OutputDirectory)) {
    throw 'OutputDirectory must identify an explicit output location.'
}

$workflowPath = Resolve-CheckoutPath -Path $WorkflowSpec
if (-not (Test-PathWithinRoot -Path $workflowPath -Root $evaluationRoot)) {
    throw "WorkflowSpec must be within the ss-review evaluation root: $workflowPath"
}
if (-not (Test-Path -LiteralPath $workflowPath -PathType Leaf)) {
    throw "WorkflowSpec not found: $workflowPath"
}
if ([IO.Path]::GetExtension($workflowPath) -notin @('.yaml', '.yml')) {
    throw "WorkflowSpec must be a YAML evaluation file: $workflowPath"
}
if (Test-PathHasReparseComponent -Path $workflowPath -Root $script:CheckoutRoot) {
    throw "WorkflowSpec cannot cross a symbolic link or junction: $workflowPath"
}

$resolvedOutput = Resolve-CheckoutPath -Path $OutputDirectory
if (Test-Path -LiteralPath $resolvedOutput -PathType Leaf) {
    throw "OutputDirectory identifies a file: $resolvedOutput"
}

$resolvedInstructions = $null
if ($PSBoundParameters.ContainsKey('InstructionDirectory')) {
    $resolvedInstructions = Resolve-CheckoutPath -Path $InstructionDirectory
    if ($resolvedInstructions.Contains(',')) {
        throw 'InstructionDirectory cannot contain a comma because Waza interprets commas as instruction-root separators.'
    }
    if (-not (Test-Path -LiteralPath $resolvedInstructions -PathType Container)) {
        throw "InstructionDirectory not found: $resolvedInstructions"
    }

    $insideTemporaryRoot = Test-PathWithinRoot -Path $resolvedInstructions -Root $temporaryRoot
    if ($insideTemporaryRoot -and
        [IO.Path]::GetRelativePath($temporaryRoot, $resolvedInstructions) -ceq '.') {
        throw 'InstructionDirectory must be a private directory under the operating system temporary directory, not the temporary root itself.'
    }
    $insideFixtureRoot = Test-PathWithinRoot -Path $resolvedInstructions -Root $fixtureRoot
    if (-not $insideTemporaryRoot -and -not $insideFixtureRoot) {
        throw 'InstructionDirectory must be within the operating system temporary directory or the ss-review evaluation fixture root.'
    }

    $instructionRoot = if ($insideTemporaryRoot) { $temporaryRoot } else { $script:CheckoutRoot }
    if (Test-PathHasReparseComponent -Path $resolvedInstructions -Root $instructionRoot) {
        throw "InstructionDirectory cannot cross a symbolic link or junction: $resolvedInstructions"
    }
}

$executable = $WazaCommand[0]
if ([IO.Path]::IsPathFullyQualified($executable) -or
    $executable -match '[\\/]') {
    $executable = Resolve-CheckoutPath -Path $executable
    if (-not (Test-Path -LiteralPath $executable -PathType Leaf)) {
        throw "Waza executable not found: $executable"
    }
} else {
    $executable = (Get-Command $executable -CommandType Application -ErrorAction Stop |
        Select-Object -First 1).Source
}

$start = [Diagnostics.ProcessStartInfo]::new($executable)
$start.UseShellExecute = $false
$start.WorkingDirectory = $script:CheckoutRoot
if ($null -eq $resolvedInstructions) {
    [void] $start.Environment.Remove('COPILOT_CUSTOM_INSTRUCTIONS_DIRS')
} else {
    $start.Environment['COPILOT_CUSTOM_INSTRUCTIONS_DIRS'] = $resolvedInstructions
}

foreach ($argument in @($WazaCommand | Select-Object -Skip 1)) {
    $start.ArgumentList.Add($argument)
}
foreach ($argument in @(
    'run',
    $workflowPath,
    '--task', $Task,
    '--model', $Model,
    '--output-dir', $resolvedOutput
)) {
    $start.ArgumentList.Add($argument)
}
if ($KeepWorkspace) {
    $start.ArgumentList.Add('--keep-workspace')
}

$process = [Diagnostics.Process]::Start($start)
try {
    $process.WaitForExit()
    # Propagate every Waza status, including success, for deterministic scripting.
    $global:LASTEXITCODE = $process.ExitCode
    if ($process.ExitCode -ne 0) {
        $exception = [InvalidOperationException]::new(
            "Waza failed with exit code $($process.ExitCode)."
        )
        $exception.Data['ExitCode'] = $process.ExitCode
        throw $exception
    }
} finally {
    $process.Dispose()
}
