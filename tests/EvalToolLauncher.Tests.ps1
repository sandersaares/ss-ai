#Requires -Version 7.6

[CmdletBinding(PositionalBinding = $false)]
param()

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $true

BeforeAll {
    $script:RepositoryRoot = Split-Path -Parent $PSScriptRoot
    $script:Launcher = Join-Path $script:RepositoryRoot 'dev/Invoke-EvalTool.ps1'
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

    It 'forwards named grade arguments from a path with spaces' {
        Invoke-EvalLauncher -ArgumentList @(
            '-Command', 'grade'
            '-Subcommand', 'review-hello-robots'
            '-Expect', 'expectation with spaces.json'
            '-Preflight'
        ) | Should -Be 0
        (Get-Content -LiteralPath $script:ArgumentsFile) -join '|' |
            Should -Be (
                'grade|review-hello-robots|--expect|' +
                'expectation with spaces.json|--preflight'
            )
    }

    It 'uses a custom Cargo target directory for prepare arguments' {
        Invoke-EvalLauncher -ArgumentList @(
            '-Command', 'prepare'
            '-Subcommand', 'review-phase3'
            '-OutputRoot', 'output with spaces'
        ) | Should -Be 0
        (Get-Content -LiteralPath $script:ArgumentsFile) -join '|' |
            Should -Be 'prepare|review-phase3|--output-root|output with spaces'
    }

    It 'resolves a relative Cargo target directory from the repository root' {
        $env:CARGO_TARGET_DIR = [IO.Path]::GetRelativePath(
            $script:RepositoryRoot,
            $script:Target
        )
        $workingDirectory = Join-Path $script:TemporaryRoot 'different working directory'
        New-Item -ItemType Directory -Path $workingDirectory | Out-Null

        Invoke-EvalLauncher -WorkingDirectory $workingDirectory -ArgumentList @(
            '-Command', 'prepare'
            '-Subcommand', 'review-phase3'
        ) | Should -Be 0
        (Get-Content -LiteralPath $script:ArgumentsFile) -join '|' |
            Should -Be 'prepare|review-phase3'
    }

    It 'preserves a non-zero eval exit code' {
        $env:SS_AI_EVAL_EXIT = '23'
        Invoke-EvalLauncher -ArgumentList @(
            '-Command', 'grade'
            '-Subcommand', 'review-delivery'
            '-Expect', 'expectation.json'
        ) | Should -Be 23
    }
}
