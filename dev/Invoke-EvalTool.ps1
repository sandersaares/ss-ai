#Requires -Version 7.6

<#
.SYNOPSIS
Builds and invokes the repository-local ss-ai evaluation executable.

.DESCRIPTION
This developer-only launcher is the common process boundary for Waza program
graders and shared specialized validators. It resolves Cargo's effective target
directory, builds the evaluation binary only when that directory lacks it, and
executes the binary without adding a repository-owned tool to PATH. The launcher
is invoked from evaluation tasks such as
evals/ss-review/tasks/stages/phase3-deduplication-and-adjudication.yaml and
evals/ss-test-audit/tasks/semantic/evidence-boundaries.yaml; the hello-robots
preflight also invokes it from evals/ss-review/heavy.eval.yaml through the
generic just eval recipe.

.PARAMETER Command
Selects the evaluation operation implemented by the ss-ai-eval binary.

.PARAMETER Spec
Names the expectation JSON consumed by the selected evaluation operation.

.EXAMPLE
pwsh -NoProfile -File dev/Invoke-EvalTool.ps1 -Command check -Spec evals/ss-review/expectations/phase3-deduplication-and-adjudication.json

Runs the same contract used by a Waza program grader. WAZA_WORKSPACE_DIR and
WAZA_TRANSCRIPT_PATH must already be set because the Phase 3 expectation
requires Waza context.
#>
[CmdletBinding(PositionalBinding = $false)]
param(
    [Parameter(Mandatory)]
    [ValidateSet('check', 'cargo-tidy', 'mutant-test')]
    [string]$Command,
    [Parameter(Mandatory)]
    [string]$Spec
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $true

# Anchor command interpretation at the checkout, not the caller's working
# directory, so Cargo metadata and relative evaluation paths share one root.
$repositoryRoot = Split-Path -Parent $PSScriptRoot
Push-Location -LiteralPath $repositoryRoot
try {
    if ([string]::IsNullOrWhiteSpace($env:CARGO_TARGET_DIR)) {
        # Cargo metadata is authoritative when no target override exists.
        $metadata = & cargo metadata --format-version 1 --no-deps |
            ConvertFrom-Json
        $targetDirectory = [string]$metadata.target_directory
    } else {
        $configuredTarget = $env:CARGO_TARGET_DIR
        if (-not [IO.Path]::IsPathRooted($configuredTarget)) {
            # Cargo and this wrapper run from the repository root, so a relative
            # target override must use that same origin regardless of where the
            # launcher was started.
            $configuredTarget = [IO.Path]::Combine($repositoryRoot, $configuredTarget)
        }
        $targetDirectory = [IO.Path]::GetFullPath($configuredTarget)
    }

    $executableName = if ([OperatingSystem]::IsWindows()) {
        'ss-ai-eval.exe'
    } else {
        'ss-ai-eval'
    }
    # Use Cargo's default unoptimized dev profile: grading runs briefly on small
    # fixtures, so avoiding release-mode rebuilds during local iteration saves
    # far more time than release optimizations would, and this shares artifacts
    # with the workflow eval before_run cargo build and local test runs.
    $executable = Join-Path $targetDirectory "debug/$executableName"
    if (-not (Test-Path -LiteralPath $executable -PathType Leaf)) {
        # The eval tool is development infrastructure: build on demand in the
        # configured Cargo target and keep it off PATH, as required by AGENTS.md.
        & cargo build --locked --quiet --package ss-ai-eval --bin ss-ai-eval
    }
    if (-not (Test-Path -LiteralPath $executable -PathType Leaf)) {
        throw "The eval executable was not produced at '$executable'."
    }

    $arguments = @($Command, '--spec', $Spec)
    $previousTargetDir = $env:CARGO_TARGET_DIR
    # Expectations using ENV:CARGO_TARGET_DIR must see Cargo's resolved target
    # directory even when the caller did not configure an override.
    $env:CARGO_TARGET_DIR = $targetDirectory
    try {
        try {
            & $executable @arguments
            # Propagate the evaluator's process result so Waza can distinguish a
            # successful launch from a failed expectation check.
            exit $LASTEXITCODE
        } catch {
            # Native command failures can surface as PowerShell exceptions.
            # Preserve an already-recorded process result rather than replacing
            # it with the wrapper's own status.
            if ($LASTEXITCODE -ne 0) {
                exit $LASTEXITCODE
            }
            throw
        }
    } finally {
        if ($null -eq $previousTargetDir) {
            Remove-Item Env:CARGO_TARGET_DIR -ErrorAction SilentlyContinue
        } else {
            $env:CARGO_TARGET_DIR = $previousTargetDir
        }
    }
} finally {
    Pop-Location
}
