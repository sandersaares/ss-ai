#Requires -Version 7.6

<#
.SYNOPSIS
Verifies the process contract of the repository-local evaluation launcher.

.DESCRIPTION
This Pester test suite protects dev/Invoke-EvalTool.ps1, which all referenced
Waza program graders use to execute ss-ai-eval. It compiles a minimal probe in an
OS-managed temporary directory outside the checkout, supplies it as the expected
Cargo target executable, and verifies argument forwarding, target-directory
resolution, path handling, and exit-code preservation without building the real
evaluation binary. It is run by scripts/Invoke-Tests.ps1 and is part of the
requested launcher and library-layout test check.

.EXAMPLE
./scripts/Invoke-Tests.ps1 -Path @('tests/EvalToolLauncher.Tests.ps1', 'tests/LibraryLayout.Tests.ps1')

Runs this suite together with the repository layout contract tests.
#>
[CmdletBinding(PositionalBinding = $false)]
param()

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $true

BeforeAll {
    $script:RepositoryRoot = Split-Path -Parent $PSScriptRoot
    $script:Launcher = Join-Path $script:RepositoryRoot 'dev/Invoke-EvalTool.ps1'
    # The probe writes no checkout state. Compiling it under the OS temp root also
    # avoids Cargo target or build artifact mutations in this test's worktree.
    $script:TemporaryRoot = Join-Path ([IO.Path]::GetTempPath()) (
        'ss-ai eval launcher ' + [guid]::NewGuid().ToString('N')
    )
    New-Item -ItemType Directory -Path $script:TemporaryRoot | Out-Null
    $script:ProbeSource = @'
use std::env;
use std::fs;
use std::process::ExitCode;

fn main() -> ExitCode {
    if let Ok(path) = env::var("SS_AI_EVAL_ARGS_FILE") {
        let text = env::args().skip(1).collect::<Vec<_>>().join("\n");
        fs::write(path, text).expect("write args");
    }
    let code = env::var("SS_AI_EVAL_EXIT")
        .ok()
        .and_then(|value| value.parse::<u8>().ok())
        .unwrap_or(0);
    ExitCode::from(code)
}
'@
    $probeSourcePath = Join-Path $script:TemporaryRoot 'eval_probe.rs'
    Set-Content -LiteralPath $probeSourcePath -Value $script:ProbeSource
    $probeFileName = 'EvalProbe'
    if ([OperatingSystem]::IsWindows()) {
        $probeFileName += '.exe'
    }
    $script:ProbeAssembly = Join-Path $script:TemporaryRoot $probeFileName
    & rustc $probeSourcePath -o $script:ProbeAssembly

    <#
    .SYNOPSIS
    Runs the launcher in a child PowerShell process.

    .DESCRIPTION
    Starts a fresh process so this test observes the launcher's real environment,
    argument binding, working-directory behavior, and process exit code instead
    of PowerShell's in-process state.

    .PARAMETER ArgumentList
    Named arguments forwarded to dev/Invoke-EvalTool.ps1.

    .PARAMETER WorkingDirectory
    Process working directory; the default exercises the normal repository-root
    invocation while the override proves launcher root anchoring.
    #>
    function Invoke-EvalLauncher {
        [CmdletBinding(PositionalBinding = $false)]
        param(
            [Parameter(Mandatory)]
            [string[]]$ArgumentList,
            [string]$WorkingDirectory = $script:RepositoryRoot
        )

        $start = [Diagnostics.ProcessStartInfo]::new()
        $start.FileName = (Get-Command pwsh -CommandType Application).Source
        $start.UseShellExecute = $false
        $start.WorkingDirectory = $WorkingDirectory
        foreach ($argument in @('-NoProfile', '-File', $script:Launcher) + $ArgumentList) {
            [void]$start.ArgumentList.Add($argument)
        }
        $process = [Diagnostics.Process]::Start($start)
        $process.WaitForExit()
        Write-Output ([int]$process.ExitCode)
    }
}

AfterAll {
    if (Test-Path -LiteralPath $script:TemporaryRoot) {
        Remove-Item -LiteralPath $script:TemporaryRoot -Recurse -Force
    }
}

Describe 'Invoke-EvalTool' {
    BeforeEach {
        $script:Target = Join-Path $script:TemporaryRoot (
            'target with spaces ' + [guid]::NewGuid().ToString('N')
        )
        $debug = Join-Path $script:Target 'debug'
        New-Item -ItemType Directory -Path $debug | Out-Null
        $probeName = if ([OperatingSystem]::IsWindows()) {
            'ss-ai-eval.exe'
        } else {
            'ss-ai-eval'
        }
        Copy-Item -LiteralPath $script:ProbeAssembly -Destination (
            Join-Path $debug $probeName
        )
        $script:ArgumentsFile = Join-Path $script:Target 'arguments.txt'
        $script:SavedTarget = $env:CARGO_TARGET_DIR
        $script:SavedArgumentsFile = $env:SS_AI_EVAL_ARGS_FILE
        $script:SavedExit = $env:SS_AI_EVAL_EXIT
        $env:CARGO_TARGET_DIR = $script:Target
        $env:SS_AI_EVAL_ARGS_FILE = $script:ArgumentsFile
        Remove-Item Env:SS_AI_EVAL_EXIT -ErrorAction SilentlyContinue
    }

    AfterEach {
        if ($null -eq $script:SavedTarget) {
            Remove-Item Env:CARGO_TARGET_DIR -ErrorAction SilentlyContinue
        } else {
            $env:CARGO_TARGET_DIR = $script:SavedTarget
        }
        if ($null -eq $script:SavedArgumentsFile) {
            Remove-Item Env:SS_AI_EVAL_ARGS_FILE -ErrorAction SilentlyContinue
        } else {
            $env:SS_AI_EVAL_ARGS_FILE = $script:SavedArgumentsFile
        }
        if ($null -eq $script:SavedExit) {
            Remove-Item Env:SS_AI_EVAL_EXIT -ErrorAction SilentlyContinue
        } else {
            $env:SS_AI_EVAL_EXIT = $script:SavedExit
        }
    }

    It 'forwards named check arguments from a path with spaces' {
        # The expectation path with spaces verifies that ProcessStartInfo's
        # argument list and the launcher's named binding preserve each token.
        Invoke-EvalLauncher -ArgumentList @(
            '-Command', 'check'
            '-Spec', 'expectation with spaces.json'
        ) | Should -Be 0
        (Get-Content -LiteralPath $script:ArgumentsFile) -join '|' |
            Should -Be 'check|--spec|expectation with spaces.json'
    }

    It 'forwards cargo tidy arguments' {
        # This covers the native evaluator mode used by ss-cargo-deps-tidy
        # tasks through dev/Invoke-EvalTool.ps1.
        Invoke-EvalLauncher -ArgumentList @(
            '-Command', 'cargo-tidy'
            '-Spec', 'expectation with spaces.json'
        ) | Should -Be 0
        (Get-Content -LiteralPath $script:ArgumentsFile) -join '|' |
            Should -Be 'cargo-tidy|--spec|expectation with spaces.json'
    }

    It 'resolves a relative Cargo target directory from the repository root' {
        # A different child process directory proves that relative CARGO_TARGET_DIR
        # is rooted at the checkout rather than the caller's location.
        $env:CARGO_TARGET_DIR = [IO.Path]::GetRelativePath(
            $script:RepositoryRoot,
            $script:Target
        )
        $workingDirectory = Join-Path $script:TemporaryRoot 'different working directory'
        New-Item -ItemType Directory -Path $workingDirectory | Out-Null

        Invoke-EvalLauncher -WorkingDirectory $workingDirectory -ArgumentList @(
            '-Command', 'mutant-test'
            '-Spec', 'expectation.json'
        ) | Should -Be 0
        (Get-Content -LiteralPath $script:ArgumentsFile) -join '|' |
            Should -Be 'mutant-test|--spec|expectation.json'
    }

    It 'preserves a non-zero eval exit code' {
        # The distinct non-zero probe exit code verifies exact pass-through rather
        # than a generic PowerShell-wrapper failure status.
        $env:SS_AI_EVAL_EXIT = '23'
        Invoke-EvalLauncher -ArgumentList @(
            '-Command', 'cargo-tidy'
            '-Spec', 'expectation.json'
        ) | Should -Be 23
    }
}
