#Requires -Version 7.7

<#
.SYNOPSIS
Checks the opt-in local self-review environment or grades the resulting review.

.DESCRIPTION
Run only on a disposable execution host with no personal instruction profile,
no remote-write credentials or tools, and a read-only evaluation checkout.
Waza does not provide those boundaries. The opt-in flag is the operator's
acknowledgement, not a probe that proves isolation. Authentication needed to
run the model is separate from permission to write to source providers.

From the checkout in that environment, set SS_REVIEW_E2E_CHECKOUT to the
absolute checkout root, SS_REVIEW_E2E_HOME to the actual disposable user's
home, CARGO_TARGET_DIR to a new private directory under the OS temp root,
and SS_REVIEW_E2E_DISPOSABLE_HOST to 1. Build the utility
with `cargo build --locked --package ss-ai --bin ss-ai` and prepend the
target's debug directory to PATH. Do not reuse a personal skill installation.
Invoke dev/ss-review/Invoke-ReviewEvaluation.ps1 with the full-self-review.yaml spec,
task local-pass-validity, a model, and an OS-temp output directory. Do not
supply an instruction directory for this default-policy trial.
The skill uses its normal cache under that user's home, not Waza's result
cache. The host must stop descendant workers at timeout and cap model spend
externally if a hard limit is required: `trials_per_task` is not a worker cap.

.EXAMPLE
# Only from the checkout root on the externally restricted disposable host.
#Requires -Version 7.7
Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $true

$env:SS_REVIEW_E2E_CHECKOUT = (Get-Location).ProviderPath
$env:SS_REVIEW_E2E_HOME = $HOME
$env:SS_REVIEW_E2E_DISPOSABLE_HOST = '1'
$root = Join-Path ([IO.Path]::GetTempPath()) ([guid]::NewGuid())
$env:CARGO_TARGET_DIR = Join-Path $root 'checkout-build'
cargo build --locked --package ss-ai --bin ss-ai
$env:PATH = (Join-Path $env:CARGO_TARGET_DIR 'debug') + [IO.Path]::PathSeparator + $env:PATH
& .\dev\ss-review\Invoke-ReviewEvaluation.ps1 -WorkflowSpec 'evals\ss-review\full-self-review.yaml' -Task 'local-pass-validity' -Model 'gpt-6.2-sol' -OutputDirectory (Join-Path $root 'results')
#>
[CmdletBinding(PositionalBinding = $false)]
param([switch] $Preflight)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $true

# No caller-selected command is run: require the binary in the declared test
# build to be the one workers would resolve. Fresh-build provenance and host
# isolation still belong to the operator.
$checkout = [IO.Path]::GetFullPath((Join-Path $PSScriptRoot '..\..\..'))
if ($env:SS_REVIEW_E2E_DISPOSABLE_HOST -cne '1' -or
    -not $env:SS_REVIEW_E2E_CHECKOUT -or
    [IO.Path]::GetRelativePath($checkout, $env:SS_REVIEW_E2E_CHECKOUT) -cne '.' -or
    -not [IO.Path]::IsPathFullyQualified($env:SS_REVIEW_E2E_CHECKOUT)) {
    throw 'Set the disposable-host opt-in and identify this active checkout; see grader help.'
}
if (-not [string]::IsNullOrEmpty($env:COPILOT_CUSTOM_INSTRUCTIONS_DIRS)) {
    throw 'This trial requires no external instruction roots.'
}
if (-not $env:SS_REVIEW_E2E_HOME -or -not [IO.Path]::IsPathFullyQualified($env:SS_REVIEW_E2E_HOME) -or
    [IO.Path]::GetRelativePath($HOME, $env:SS_REVIEW_E2E_HOME) -cne '.') {
    throw 'The executing user must have the declared disposable home for the skill cache.'
}
if (-not $env:CARGO_TARGET_DIR -or -not [IO.Path]::IsPathFullyQualified($env:CARGO_TARGET_DIR)) {
    throw 'Set CARGO_TARGET_DIR to the absolute OS-temp build directory for this checkout.'
}
$relative = [IO.Path]::GetRelativePath([IO.Path]::GetTempPath(), $env:CARGO_TARGET_DIR)
if ($relative -eq '.' -or $relative -match '^\.\.([\\/]|$)' -or [IO.Path]::IsPathFullyQualified($relative)) {
    throw 'The checkout build must be in a private directory under the OS temp root.'
}
$utility = (Get-Command ss-ai -CommandType Application -ErrorAction Stop | Select-Object -First 1).Source
$expectedBin = Join-Path $env:CARGO_TARGET_DIR 'debug'
if ([IO.Path]::GetRelativePath($expectedBin, (Split-Path $utility)) -cne '.') {
    throw "PATH resolves ss-ai outside the declared checkout build: $utility"
}
if ($Preflight) {
    if (Test-Path -LiteralPath (Join-Path $HOME '.copilot\cache\ss-review\focus-areas\v1')) {
        throw 'The cold trial requires a fresh disposable user cache; do not clear an existing cache.'
    }
    Write-Output "Using checkout $checkout and utility $utility. Native task capabilities still require runtime verification."
    return
}

# Use the evaluator-owned source as the oracle, not a digest supplied by the model.
. (Join-Path $checkout 'evals\ss-review\fixtures\e2e\lib\SelfReviewEvidence.ps1')

function Assert-SameContent {
    param([string] $Expected, [string] $Actual)
    if ((Get-FileHash -LiteralPath $Expected).Hash -cne (Get-FileHash -LiteralPath $Actual).Hash) {
        throw "Content differs from expected: $Actual"
    }
}

$workspace = $env:WAZA_WORKSPACE_DIR
$relative = [IO.Path]::GetRelativePath([IO.Path]::GetTempPath(), $workspace)
if ($relative -eq '.' -or $relative -match '^\.\.([\\/]|$)' -or [IO.Path]::IsPathFullyQualified($relative)) {
    throw 'Expected a private task workspace under the OS temp root.'
}
$state = Join-Path $workspace 'review-state'
$manifest = Join-Path $state 'review-work\manifest.json'
if (-not (Test-Path -LiteralPath $manifest -PathType Leaf)) {
    throw 'No review-work manifest: inspect the transcript for a capability blocker or incomplete run.'
}
$context = Get-Content -Raw -LiteralPath $env:WAZA_GRADING_CONTEXT | ConvertFrom-Json -AsHashtable
Assert-ReviewPhaseDispatch -Events $context.tool_events

$oracle = Join-Path $checkout 'evals\ss-review\fixtures\e2e\local-pass-validity\subject'
Assert-ReviewFixtureTree -Expected $oracle -Actual (Join-Path $workspace 'subject')
Assert-ReviewFixtureTree -Expected $oracle -Actual (Join-Path $workspace 'pinned-subject')
$inventory = Get-Content -Raw -LiteralPath (Join-Path $state 'review-work\file-inventory.json') | ConvertFrom-Json
$expectedNames = @('day-pass.js', 'trial-pass.js')
$actualNames = @($inventory | ForEach-Object { [IO.Path]::GetFileName($_.path) })
if (Compare-Object $expectedNames $actualNames -CaseSensitive) {
    throw 'The verified inventory must cover exactly the two fixture files.'
}
foreach ($entry in $inventory) {
    $name = [IO.Path]::GetFileName($entry.path)
    $pinned = Join-Path $workspace "pinned-subject\$name"
    if (-not (Test-ReviewFileIdentity $pinned $entry.path)) {
        throw "Inventory does not reference the requested immutable snapshot: $name"
    }
}

# Re-run the native preparation, coverage and classification gates. Undecided
# findings may be delivered in self-review, but not passed off as human approvals.
$overview = & $utility workflow validate-overview --path (Join-Path $state 'content-overview.md') | ConvertFrom-Json
if ($overview.isValid -ne $true) { throw 'The delivered overview did not validate.' }
$coverage = & $utility workflow validate-review-work --artifact-directory (Join-Path $state 'findings') --manifest-path $manifest |
    ConvertFrom-Json
if ($coverage.isValid -ne $true) { throw 'Review-work validation did not pass.' }
$candidates = & $utility workflow validate-candidates --path (Join-Path $state 'merge-candidates.json') --index-path (Join-Path $state 'finding-index.json') |
    ConvertFrom-Json
if ($candidates.status -ne 'Valid') { throw 'The deduplication candidates did not validate.' }
$findingsPath = Join-Path $state 'findings.json'
$decisionsPath = Join-Path $state 'audit-decisions.json'
$classification = & $utility workflow audit-poll-classification --artifact-path $findingsPath --decisions-path $decisionsPath |
    ConvertFrom-Json
if ($classification.isComplete -ne $true) { throw 'Self-review classification is incomplete.' }
$log = Get-Content -Raw -LiteralPath $decisionsPath | ConvertFrom-Json
if ($log.decisions | Where-Object { $_.decision -notin @('needs-audit', 'auto-approved') }) {
    throw 'Self-review must not record human verdicts.'
}
$diagnostics = Get-Content -Raw -LiteralPath (Join-Path $state 'focus-area-cache-diagnostics.json') | ConvertFrom-Json
if ($diagnostics.userInstructionFileCount -ne 0) { throw 'Unexpected user instruction sources.' }

$artifact = Get-Content -Raw -LiteralPath $findingsPath | ConvertFrom-Json
if ($artifact.kind -cne 'consolidated') { throw 'Expected the consolidated finding artifact.' }
$delivery = Get-ReviewTerminalMessage -Transcript $context.transcript
Assert-ReviewDelivery -Response $delivery -State $state -Findings $artifact.findings -AuditIds $classification.auditFindingIds
# Re-render outside the reviewed artifacts: title-only or stale reports must not pass.
$check = Join-Path $workspace ([IO.Path]::GetRandomFileName())
$null = New-Item -ItemType Directory -Path $check
try {
    $expected = & $utility workflow prepare-markdown --path $findingsPath --destination tracker --output-directory $check --combined-path (Join-Path $check 'combined.md') |
        ConvertFrom-Json
    Assert-SameContent -Expected $expected.combinedPath -Actual (Join-Path $state 'self-review-findings.md')
    foreach ($item in $expected.findings) {
        Assert-SameContent -Expected $item.path -Actual (Join-Path $state "self-review-rendered\$($item.findingId).md")
    }
} finally {
    Remove-Item -Recurse -Force -LiteralPath $check
}

$detected = $false
foreach ($finding in $artifact.findings) {
    $path = $finding.anchor.path
    if ($path -ceq 'trial-pass.js') { throw 'The correct trial-pass implementation received a finding.' }
    if ($path -ceq 'day-pass.js' -and (Test-DayPassRecommendation -Recommendation $finding.recommendedAction)) {
        $detected = $true
    }
}
if (-not $detected) { throw 'No anchored finding proposed the specified day-pass behavior in a scoreable outcome table.' }
Write-Output "Local review delivery and fixture checks passed; $(@($classification.auditFindingIds).Count) findings remain unaudited."
