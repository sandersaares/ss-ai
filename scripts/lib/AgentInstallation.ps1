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

    # Check every destination before publishing any file so one collision cannot leave a
    # partially updated set of managed profiles.
    foreach ($profile in $profiles) {
        $targetPath = Join-Path $TargetRoot $profile.Name
        $existing = Get-Item -LiteralPath $targetPath -Force -ErrorAction SilentlyContinue
        if ($null -eq $existing -or $existing.Attributes.HasFlag([IO.FileAttributes]::ReparsePoint)) {
            continue
        }
        if (-not [IO.File]::ReadAllText($targetPath).Contains($ownershipMarker)) {
            throw "Agent profile installation collision: '$targetPath' is not managed by ss-ai; preserve or relocate it before installation."
        }
    }

    [void][IO.Directory]::CreateDirectory($TargetRoot)
    foreach ($profile in $profiles) {
        $targetPath = Join-Path $TargetRoot $profile.Name
        $temporaryPath = Join-Path $TargetRoot (".{0}.{1:D}.tmp" -f $profile.Name, [guid]::NewGuid())
        Copy-Item -LiteralPath $profile.FullName -Destination $temporaryPath

        try {
            $existing = Get-Item -LiteralPath $targetPath -Force -ErrorAction SilentlyContinue
            if ($null -ne $existing -and $existing.Attributes.HasFlag([IO.FileAttributes]::ReparsePoint)) {
                # A symlink can target data owned elsewhere; replacing the link itself avoids
                # following it while switching the installation to a regular managed file.
                Remove-Item -LiteralPath $targetPath -Force
            }
            [IO.File]::Move($temporaryPath, $targetPath, $true)
        } finally {
            if (Test-Path -LiteralPath $temporaryPath) {
                Remove-Item -LiteralPath $temporaryPath -Force
            }
        }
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
