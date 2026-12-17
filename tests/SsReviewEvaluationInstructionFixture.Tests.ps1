#Requires -Version 7.6

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $true

BeforeAll {
    . (Join-Path $PSScriptRoot 'lib\Resolve-CheckoutNativeExecutable.ps1')
    $script:RepoRoot = Split-Path -Parent $PSScriptRoot
    $script:SkillRoot = Join-Path $script:RepoRoot 'skills\ss-review'
    $script:FixtureRoot = Join-Path $script:RepoRoot 'evals\ss-review\fixtures\instruction-sources'
    $script:Native = Resolve-CheckoutNativeExecutable -RepoRoot $script:RepoRoot

    # Runs the production snapshot command in an isolated child environment.
    function Invoke-InstructionSnapshot {
        [CmdletBinding(PositionalBinding = $false)]
        param(
            [Parameter(Mandatory)]
            [string] $InstructionRoot,

            [Parameter(Mandatory)]
            [string] $SessionState
        )

        $start = [Diagnostics.ProcessStartInfo]::new($script:Native)
        $start.UseShellExecute = $false
        $start.WorkingDirectory = $script:RepoRoot
        $start.RedirectStandardOutput = $true
        $start.RedirectStandardError = $true
        $start.StandardOutputEncoding = [Text.UTF8Encoding]::new($false, $true)
        $start.StandardErrorEncoding = [Text.UTF8Encoding]::new($false, $true)
        $start.Environment['COPILOT_CUSTOM_INSTRUCTIONS_DIRS'] = $InstructionRoot
        foreach ($argument in @(
            'workflow', 'snapshot-instructions',
            "--session-state=$SessionState",
            "--skill-root=$script:SkillRoot"
        )) {
            $start.ArgumentList.Add($argument)
        }

        $process = [Diagnostics.Process]::Start($start)
        try {
            $stdout = $process.StandardOutput.ReadToEndAsync()
            $stderr = $process.StandardError.ReadToEndAsync()
            $process.WaitForExit()
            [pscustomobject]@{
                ExitCode = $process.ExitCode
                StandardOutput = $stdout.GetAwaiter().GetResult()
                StandardError = $stderr.GetAwaiter().GetResult()
            }
        } finally {
            $process.Dispose()
        }
    }
}

Describe 'ss-review evaluation instruction fixture' {
    BeforeEach {
        # Pester owns this OS-temporary directory, so all mutable snapshot state stays
        # outside the checkout and is removed regardless of the assertion outcome.
        $script:SessionState = Join-Path $TestDrive ([guid]::NewGuid().ToString('N'))
        [void][IO.Directory]::CreateDirectory($script:SessionState)
    }

    It 'discovers only the fixed instruction sources and preserves their bytes' {
        $process = Invoke-InstructionSnapshot `
            -InstructionRoot $script:FixtureRoot `
            -SessionState $script:SessionState

        $process.ExitCode | Should -Be 0 -Because $process.StandardError
        $snapshot = $process.StandardOutput | ConvertFrom-Json
        $snapshot.schemaVersion | Should -Be 1
        $snapshot.externalFileCount | Should -Be 2
        @($snapshot.roots).Count | Should -Be 1
        $snapshot.roots[0].path | Should -BeExactly ([IO.Path]::GetFullPath($script:FixtureRoot))
        $snapshot.roots[0].fileCount | Should -Be 2
        $snapshot.snapshotIdentity | Should -Not -BeNullOrEmpty

        $snapshotRoot = Join-Path $snapshot.sourceDirectory $snapshot.roots[0].prefix
        $actualPaths = @(
            Get-ChildItem -LiteralPath $snapshotRoot -Recurse -File -Force |
                ForEach-Object { [IO.Path]::GetRelativePath($snapshotRoot, $_.FullName) } |
                Sort-Object -CaseSensitive
        )
        $expectedPaths = @(
            'AGENTS.md',
            (Join-Path '.github\instructions' 'powershell.instructions.md')
        ) | Sort-Object -CaseSensitive
        $actualPaths | Should -BeExactly $expectedPaths

        foreach ($relativePath in $expectedPaths) {
            $sourcePath = Join-Path $script:FixtureRoot $relativePath
            $snapshotPath = Join-Path $snapshotRoot $relativePath
            [IO.File]::ReadAllBytes($snapshotPath) |
                Should -Be ([IO.File]::ReadAllBytes($sourcePath))
        }

        Test-Path -LiteralPath (
            Join-Path $snapshotRoot '.github\instructions\references\review-policy.md'
        ) | Should -BeFalse
        Test-Path -LiteralPath (Join-Path $snapshotRoot 'background-notes.md') |
            Should -BeFalse
        [IO.File]::ReadAllBytes((Join-Path $snapshot.sourceDirectory 'skill\focus-areas.md')) |
            Should -Be ([IO.File]::ReadAllBytes((Join-Path $script:SkillRoot 'focus-areas.md')))
    }

    It 'rejects an unknown configured instruction root' {
        $missingRoot = Join-Path $TestDrive 'missing-instruction-root'

        $process = Invoke-InstructionSnapshot `
            -InstructionRoot $missingRoot `
            -SessionState $script:SessionState

        $process.ExitCode | Should -Not -Be 0
        $process.StandardError | Should -Match 'configured instruction root'
        Test-Path -LiteralPath (Join-Path $script:SessionState 'instruction-set-source') |
            Should -BeFalse
    }
}
