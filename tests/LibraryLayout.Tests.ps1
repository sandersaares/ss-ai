#Requires -Version 7.6

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $true

BeforeAll {
    $script:RepoRoot = Split-Path -Parent $PSScriptRoot
    $script:Scripts = Join-Path $script:RepoRoot 'scripts'

    # Skills ship their own executable scripts and libraries and follow the same layout, so they are
    # held to the same conventions as the repository-level scripts directory.
    $script:SkillScriptRoots = @(
        Get-ChildItem -LiteralPath (Join-Path $script:RepoRoot 'skills') -Directory |
            ForEach-Object { Join-Path $_.FullName 'scripts' } |
            Where-Object { Test-Path -LiteralPath $_ -PathType Container }
    )
    # Development tools use skill-specific subfolders rather than executable skill installations.
    # Include each executable directory so relocation cannot bypass the script conventions.
    $developmentRoot = Join-Path $script:RepoRoot 'dev'
    $developmentScriptRoots = @($developmentRoot) + @(
        Get-ChildItem -LiteralPath $developmentRoot -Recurse -Filter '*.ps1' -File |
            Where-Object { $_.Directory.Name -ne 'lib' } |
            Select-Object -ExpandProperty DirectoryName -Unique
    )
    # Root Install.ps1 is an executable too; its sibling documentation is not a library.
    # Pester helpers use the same lib layout as installed scripts even though they
    # are not shipped as agent-facing commands.
    $script:ScriptRoots = @(
        $script:RepoRoot
        $script:Scripts
        (Join-Path $script:RepoRoot 'tests')
    ) + $script:SkillScriptRoots + $developmentScriptRoots
}

Describe 'PowerShell library layout' {
    It 'routes focus-area leaf batch recipes through native commands' -ForEach @(
        @{ Recipe = 'prepare-focus-area-leaf-batch.md'; Command = 'ss-ai workflow prepare-focus-area-leaf-batch' }
        @{ Recipe = 'validate-focus-area-leaf-batch.md'; Command = 'ss-ai workflow validate-focus-area-leaf-batch' }
        @{ Recipe = 'record-focus-area-leaf-dispatch.md'; Command = 'ss-ai workflow record-focus-area-leaf-dispatch' }
        @{ Recipe = 'reconcile-focus-area-leaf-batch.md'; Command = 'ss-ai workflow reconcile-focus-area-leaf-batch' }
    ) {
        $recipePath = Join-Path $script:RepoRoot "skills/ss-review/pwsh-calls/$Recipe"
        $content = Get-Content -LiteralPath $recipePath -Raw
        $content | Should -Match ([regex]::Escape($Command))
        $content | Should -Not -Match '(?im)^\s*pwsh\b[^\r\n]*\s-File\b'
    }

    It 'loads each library independently under strict mode' {
        foreach ($scriptRoot in $script:ScriptRoots) {
            $libraryRoot = Join-Path $scriptRoot 'lib'
            if (-not (Test-Path -LiteralPath $libraryRoot -PathType Container)) { continue }
            foreach ($library in (Get-ChildItem -LiteralPath $libraryRoot -Filter '*.ps1' -File)) {
                $initialSessionState =
                    [System.Management.Automation.Runspaces.InitialSessionState]::CreateDefault()
                $powerShell = [System.Management.Automation.PowerShell]::Create(
                    $initialSessionState
                )
                $runspace = $powerShell.Runspace
                try {
                    [void] $powerShell.AddScript(@'
Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
. $args[0]
'@)
                    [void] $powerShell.AddArgument($library.FullName)
                    [void] $powerShell.Invoke()
                    $powerShell.HadErrors | Should -BeFalse -Because $library.Name
                    @($powerShell.Streams.Error) | Should -HaveCount 0 -Because $library.Name
                } finally {
                    $runspace.Dispose()
                    $powerShell.Dispose()
                }
            }
        }
    }
}
