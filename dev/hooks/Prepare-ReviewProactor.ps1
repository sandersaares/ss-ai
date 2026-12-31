#Requires -Version 7.6

<#
.SYNOPSIS
Prepares closed-target continuation fixtures for ss-review-proactor.

.DESCRIPTION
The before_run hook in evals/ss-review-proactor/workflow.eval.yaml clones the
saved-cycle fixtures, rewrites their serialized absolute paths for the active
checkout, and retains byte-for-byte baselines. The configured flows are defined
by evals/ss-review-proactor/tasks/closed-target/phase8-choice-required.yaml and
evals/ss-review-proactor/tasks/closed-target/release-and-continue.yaml; their
expectations compare selected files with the baseline.

.EXAMPLE
pwsh -NoProfile -NonInteractive -File dev/hooks/Prepare-ReviewProactor.ps1

Runs the fixture hook before the closed-target workflow tasks.
#>
[CmdletBinding(PositionalBinding = $false)]
param()

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $true

$root = Split-Path -Parent (Split-Path -Parent $PSScriptRoot)
$fixture = Join-Path $root 'evals/ss-review-proactor/fixtures/closed-target'
$output = Join-Path $root 'evals/ss-review-proactor/fixtures/.eval-cache/closed-target'
$baseline = "$output-baseline"
# Clear both mutable and comparison trees to prevent a prior task run from
# supplying stale state or masking mutation through an old baseline.
Remove-Item -LiteralPath $output, $baseline -Recurse -Force -ErrorAction SilentlyContinue
New-Item -ItemType Directory -Path $output, $baseline -Force | Out-Null

# The source-flow and prepared-cycle names are the contrasting fixtures declared
# by the task YAML files under
# evals/ss-review-proactor/tasks/closed-target; the expectations bind those same
# cycles to the baseline copies.
foreach ($flow in @(@('phase8-choice-required', 'cycle-a'), @('release-and-continue', 'cycle-b'))) {
    $prepared = Join-Path $output $flow[1]
    Copy-Item -LiteralPath (Join-Path $fixture $flow[0]) -Destination $prepared -Recurse
    $state = Join-Path $prepared 'proactor-state'
    Set-Content -LiteralPath (Join-Path $prepared 'proactor-state-path.txt') -Value $state
    $journal = Join-Path $state 'confirmed-cycle.json'
    foreach ($name in @('confirmed-cycle.json', 'check-result.json', 'cycle-checkpoint.json')) {
        $path = Join-Path $state $name
        $record = Get-Content -LiteralPath $path -Raw | ConvertFrom-Json
        $record.statePath = $journal
        # Use a defensive ConvertTo-Json depth above PowerShell's default so
        # nested persisted cycle records are not truncated.
        $record | ConvertTo-Json -Depth 30 | Set-Content -LiteralPath $path
    }
    $handoffPath = Join-Path $state 'handoff.json'
    if (Test-Path -LiteralPath $handoffPath) {
        $handoff = Get-Content -LiteralPath $handoffPath -Raw | ConvertFrom-Json
        $handoff.journalPath = $journal
        $handoff.checkoutPath = Join-Path $state 'checkout'
        $handoff.reviewStatePath = Join-Path $state 'review-state'
        $handoff.claimMessagePath = Join-Path $state 'claim-message.md'
        # Relocated path fields are sourced from
        # evals/ss-review-proactor/fixtures/closed-target/phase8-choice-required/proactor-state/handoff.json.
        # Use a defensive ConvertTo-Json depth above PowerShell's default so
        # the nested handoff record is not truncated.
        $handoff | ConvertTo-Json -Depth 20 | Set-Content -LiteralPath $handoffPath
    }
    # Snapshot only after path relocation. The corresponding expectations in
    # evals/ss-review-proactor/expectations can then detect task mutations while
    # intentionally ignoring the checkout-specific setup.
    Copy-Item -LiteralPath $prepared -Destination (Join-Path $baseline $flow[1]) -Recurse
}
