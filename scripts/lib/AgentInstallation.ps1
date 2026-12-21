#Requires -Version 7.6

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $true

# User-scoped links expose skills without copying their runtime files.
# Preserve non-link content and make incomplete installation an explicit error.
function Set-AgentDirectoryLink {
    [CmdletBinding(PositionalBinding = $false)]
    param(
        [Parameter(Mandatory)][string] $Source,
        [Parameter(Mandatory)][string] $Path
    )

    if (-not (Test-Path -LiteralPath $Source -PathType Container)) {
        throw "Agent source directory not found: $Source"
    }
    $existing = Get-Item -LiteralPath $Path -Force -ErrorAction SilentlyContinue
    if ($null -ne $existing) {
        if (-not $existing.Attributes.HasFlag([IO.FileAttributes]::ReparsePoint)) {
            throw "Agent installation collision: '$Path' is not a symlink or junction; preserve or relocate it before installation."
        }
        Remove-Item -LiteralPath $Path -Force
    }
    [void][IO.Directory]::CreateDirectory((Split-Path -Parent $Path))
    $linkType = if ($IsWindows) { 'Junction' } else { 'SymbolicLink' }
    New-Item -ItemType $linkType -Path $Path -Target $Source | Out-Null
    Write-Host "Linked $(Split-Path -Leaf $Path) -> $Source" -ForegroundColor Yellow
}

# Probes filesystem behavior through existing directory entries so read-only
# source checkouts remain untouched.
function Get-AgentPathComparison {
    [CmdletBinding(PositionalBinding = $false)]
    param([Parameter(Mandatory)][string] $Root)

    $entryPaths = [IO.Directory]::GetFileSystemEntries($Root)
    $entryNames = [Collections.Generic.HashSet[string]]::new(
        [StringComparer]::Ordinal
    )
    foreach ($entryPath in $entryPaths) {
        [void]$entryNames.Add([IO.Path]::GetFileName($entryPath))
    }

    foreach ($entryPath in $entryPaths) {
        $entryName = [IO.Path]::GetFileName($entryPath)
        if ($entryName -notmatch '[a-zA-Z]') {
            continue
        }
        $flippedName = -join @(
            [char[]]$entryName | ForEach-Object {
                if ($_ -ge [char]'a' -and $_ -le [char]'z') {
                    [char]([int]$_ - [int][char]'a' + [int][char]'A')
                } elseif ($_ -ge [char]'A' -and $_ -le [char]'Z') {
                    [char]([int]$_ - [int][char]'A' + [int][char]'a')
                } else {
                    $_
                }
            }
        )
        if ($entryNames.Contains($flippedName)) {
            continue
        }
        $flippedPath = Join-Path $Root $flippedName
        if ([IO.File]::Exists($flippedPath) -or
            [IO.Directory]::Exists($flippedPath)) {
            return [StringComparison]::OrdinalIgnoreCase
        }
        # One conclusive probe is enough; another name cannot change the
        # filesystem behavior and would only add filesystem lookups.
        return [StringComparison]::Ordinal
    }

    # With no usable entry, preserve conservative exact-case identity without
    # manufacturing a probe file in the directory.
    return [StringComparison]::Ordinal
}

<#
.SYNOPSIS
    Determines whether an installed agent profile is owned by this checkout.
#>
function Test-AgentInstallationOwned {
    [CmdletBinding(PositionalBinding = $false)]
    param(
        [Parameter(Mandatory)][IO.FileSystemInfo] $Existing,
        [Parameter(Mandatory)][string] $AgentsSource,
        [Parameter(Mandatory)][string] $OwnershipMarker,
        [Parameter(Mandatory)][StringComparison] $PathComparison,
        [Parameter(Mandatory)][StringComparison] $SourcePathComparison
    )

    if (-not $Existing.Attributes.HasFlag([IO.FileAttributes]::ReparsePoint)) {
        return [IO.File]::ReadAllText($Existing.FullName).Contains($OwnershipMarker)
    }

    $sourceRoot = (Resolve-Path -LiteralPath $AgentsSource -ErrorAction Stop).Path
    $sourcePrefix = [IO.Path]::TrimEndingDirectorySeparator($sourceRoot) +
        [IO.Path]::DirectorySeparatorChar
    $targets = @($Existing.Target)
    if ($targets.Count -ne 1 -or [string]::IsNullOrEmpty([string]$targets[0])) {
        return $false
    }

    $targetPath = [string]$targets[0]
    if (-not [IO.Path]::IsPathFullyQualified($targetPath)) {
        $targetPath = Join-Path (Split-Path -Parent $Existing.FullName) $targetPath
    }
    $targetPath = [IO.Path]::GetFullPath($targetPath)
    $resolved = Resolve-Path -LiteralPath $targetPath -ErrorAction SilentlyContinue
    $identityPath = if ($null -eq $resolved) { $targetPath } else { $resolved.Path }

    return $identityPath.StartsWith($sourcePrefix, $SourcePathComparison) -or
        [string]::Equals($identityPath, $sourceRoot, $SourcePathComparison)
}

# User-scoped skill links avoid exposing maintainer scripts on PATH.
function Install-CopilotSkills {
    [CmdletBinding(PositionalBinding = $false)]
    param(
        [string] $SkillsSource = (Join-Path (Split-Path -Parent (Split-Path -Parent $PSScriptRoot)) 'skills'),
        [string] $TargetRoot = (Join-Path $HOME '.copilot\skills')
    )

    foreach ($skill in Get-ChildItem -LiteralPath $SkillsSource -Directory) {
        Set-AgentDirectoryLink -Source $skill.FullName -Path (Join-Path $TargetRoot $skill.Name)
    }
}

# Installs managed custom-agent profiles while preserving unrelated user profiles.
function Install-CopilotAgents {
    [CmdletBinding(PositionalBinding = $false)]
    param(
        [string] $AgentsSource = (Join-Path (Split-Path -Parent (Split-Path -Parent $PSScriptRoot)) 'agents'),
        [string] $TargetRoot = (Join-Path $HOME '.copilot\agents')
    )

    $ownershipMarker = '<!-- ss-ai-managed-agent -->'
    $profiles = @(Get-ChildItem -LiteralPath $AgentsSource -File -Filter '*.agent.md')
    [void][IO.Directory]::CreateDirectory($TargetRoot)
    $pathComparison = Get-AgentPathComparison -Root $TargetRoot
    $sourcePathComparison = Get-AgentPathComparison -Root $AgentsSource

    # Check every destination before publishing any file so one collision cannot leave a
    # partially updated set of managed profiles.
    foreach ($profile in $profiles) {
        $targetPath = Join-Path $TargetRoot $profile.Name
        $existing = Get-Item -LiteralPath $targetPath -Force -ErrorAction SilentlyContinue
        if ($null -eq $existing) {
            continue
        }
        if (-not (Test-AgentInstallationOwned `
                    -Existing $existing `
                    -AgentsSource $AgentsSource `
                    -OwnershipMarker $ownershipMarker `
                    -PathComparison $pathComparison `
                    -SourcePathComparison $sourcePathComparison)) {
            throw "Agent profile installation collision: '$targetPath' is not managed by ss-ai; preserve or relocate it before installation."
        }
    }

    foreach ($profile in $profiles) {
        $targetPath = Join-Path $TargetRoot $profile.Name
        $temporaryPath = Join-Path $TargetRoot (".{0}.{1:D}.tmp" -f $profile.Name, [guid]::NewGuid())
        Copy-Item -LiteralPath $profile.FullName -Destination $temporaryPath

        try {
            $existing = Get-Item -LiteralPath $targetPath -Force -ErrorAction SilentlyContinue
            if ($null -ne $existing -and -not (Test-AgentInstallationOwned `
                        -Existing $existing `
                        -AgentsSource $AgentsSource `
                        -OwnershipMarker $ownershipMarker `
                        -PathComparison $pathComparison `
                        -SourcePathComparison $sourcePathComparison)) {
                throw "Agent profile installation collision: '$targetPath' is not managed by ss-ai; preserve or relocate it before installation."
            }
            # Move with replacement atomically swaps a managed symlink for a regular
            # profile without exposing a missing path or following its target.
            [IO.File]::Move($temporaryPath, $targetPath, $true)
        } finally {
            if (Test-Path -LiteralPath $temporaryPath) {
                Remove-Item -LiteralPath $temporaryPath -Force
            }
        }
    }

    $profileNameComparer = if (
        $pathComparison -eq [StringComparison]::OrdinalIgnoreCase
    ) {
        [StringComparer]::OrdinalIgnoreCase
    } else {
        [StringComparer]::Ordinal
    }
    $profileNames = [Collections.Generic.HashSet[string]]::new($profileNameComparer)
    foreach ($profile in $profiles) {
        [void]$profileNames.Add($profile.Name)
    }

    # Prune only after every current profile is installed, so an installation
    # failure cannot remove a retired profile while leaving the active set stale.
    foreach ($candidate in Get-ChildItem -LiteralPath $TargetRoot -File -Force -Filter '*.agent.md') {
        if ($profileNames.Contains($candidate.Name) -or -not (Test-AgentInstallationOwned `
                    -Existing $candidate `
                    -AgentsSource $AgentsSource `
                    -OwnershipMarker $ownershipMarker `
                    -PathComparison $pathComparison `
                    -SourcePathComparison $sourcePathComparison)) {
            continue
        }
        # Remove the directory entry itself; Remove-Item must not follow a link
        # into the source tree and delete its target.
        Remove-Item -LiteralPath $candidate.FullName -Force
    }
}

# Build failures must precede skill activation and legacy cleanup; settings stay client-owned.
function Invoke-AiInstallation {
    [CmdletBinding(PositionalBinding = $false)]
    param([string] $HomeDirectory = $HOME)

    if (-not ($IsWindows -or $IsLinux)) {
        throw 'Install.ps1 supports Windows and Linux (Ubuntu); PowerShell-only helpers also support macOS.'
    }
    $repository = Split-Path -Parent (Split-Path -Parent $PSScriptRoot)
    $agentsDirectory = Join-Path $HomeDirectory '.config\ss-ai\agents'
    Install-SkillsUtility
    Install-CopilotSkills -TargetRoot (Join-Path $HomeDirectory '.copilot\skills')
    Install-CopilotAgents -TargetRoot (Join-Path $HomeDirectory '.copilot\agents')
    if ($IsWindows) {
        Remove-LegacyCopilotInstructionRegistration -AgentsDirectory $agentsDirectory -HomeDirectory $HomeDirectory
    } else {
        Remove-LegacyBashEnvironment -AgentsDirectory $agentsDirectory -HomeDirectory $HomeDirectory
    }

    # Only the current checkout's obsolete instruction link is ours to remove.
    # Other links and non-link content can belong to a separate instruction provider.
    $instructionLink = Join-Path $agentsDirectory '.github\instructions'
    $existing = Get-Item -LiteralPath $instructionLink -Force -ErrorAction SilentlyContinue
    if ($null -ne $existing -and $existing.Attributes.HasFlag([IO.FileAttributes]::ReparsePoint) -and
        $existing.Target -ceq (Join-Path $repository 'instructions')) {
        Remove-Item -LiteralPath $instructionLink -Force
    }
    Write-Host 'AI installation complete. Start a new shell and agent session.' -ForegroundColor Green
}
