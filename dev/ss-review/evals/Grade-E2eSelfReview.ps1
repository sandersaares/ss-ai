#Requires -Version 7.6

<#
.SYNOPSIS
Checks an opt-in local self-review environment or grades the resulting review.

.DESCRIPTION
Run from the active checkout on the user's existing host. Both evaluations are
local-only: the tasks request normal ss-review self-review, which does not
perform remote writes, and the runner removes
COPILOT_CUSTOM_INSTRUCTIONS_DIRS from Waza's environment. The runner and this
grader do not provide a sandbox; Waza or the Copilot SDK may still receive
personal context through other configuration mechanisms. They also do not
remove model credentials or guarantee that every runtime process is isolated.

Build ss-ai into an OS-temp CARGO_TARGET_DIR and run with that target's debug
directory first on PATH. The full-review lane directs focus preparation to a
cache inside the Waza workspace. The one-focus lane instead requires an
explicit, caller-owned cache directory under the OS temp root, so repeated
trials can share native cache entries without selecting the normal user cache.
The grader verifies the persisted cache configuration and rejects workspaces
outside the OS temp root.
The one-focus lane stages a task-specific skill root whose only focus-area
guidance input is the evaluator-owned criterion. The staged copy retains the
ordinary workflow guidance, and Waza or the Copilot SDK may still inject
separate context. This lane evaluates the ordinary workflow with reduced
review guidance; it does not cover the full built-in guidance set.

The host must stop descendant workers at timeout and cap model spend externally
if a hard limit is required. The Waza task timeout and trial count do not cap
total task time, descendant workers, or model spending.

.EXAMPLE
# From the active checkout root on the existing host.
#Requires -Version 7.6
Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $true

$env:SS_REVIEW_E2E_CHECKOUT = (Get-Location).ProviderPath
$root = Join-Path ([IO.Path]::GetTempPath()) ([guid]::NewGuid())
$env:CARGO_TARGET_DIR = Join-Path $root 'checkout-build'
cargo build --locked --package ss-ai --bin ss-ai
$env:PATH = (Join-Path $env:CARGO_TARGET_DIR 'debug') + [IO.Path]::PathSeparator + $env:PATH
& .\dev\ss-review\Invoke-ReviewEvaluation.ps1 -WorkflowSpec 'evals\ss-review\full-self-review.eval.yaml' -Task 'local-pass-validity' -Model 'gpt-6.1-terra' -OutputDirectory (Join-Path $root 'results') -KeepWorkspace
# Retain $root and the Waza workspace until inspection or re-grading is complete.

.EXAMPLE
# Run one reduced-guidance trial from the active checkout root.
#Requires -Version 7.6
Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $true

$env:SS_REVIEW_E2E_CHECKOUT = (Get-Location).ProviderPath
$root = Join-Path ([IO.Path]::GetTempPath()) ([guid]::NewGuid())
$env:CARGO_TARGET_DIR = Join-Path $root 'checkout-build'
$env:SS_REVIEW_ONE_FOCUS_CACHE_DIR = Join-Path $root 'one-focus-cache'
$env:SS_REVIEW_ONE_FOCUS_SKILL_ROOT = Join-Path $root 'one-focus-skill'
cargo build --locked --package ss-ai --bin ss-ai
$env:PATH = (Join-Path $env:CARGO_TARGET_DIR 'debug') + [IO.Path]::PathSeparator + $env:PATH
& .\dev\ss-review\Invoke-ReviewEvaluation.ps1 -WorkflowSpec 'evals\ss-review\one-focus-self-review.eval.yaml' -Task 'one-focus-local-pass-validity' -Model 'gpt-6.1-terra' -OutputDirectory (Join-Path $root 'results') -KeepWorkspace
# A later trial can reuse the cache and build with a new staged skill root.
# Retain $root and the Waza workspace until inspection or re-grading is complete.
#>
[CmdletBinding(PositionalBinding = $false)]
param(
    [switch] $Preflight,
    [switch] $OneFocus
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $true

# No caller-selected command is run. Require the binary in the declared temp
# checkout build to be the one workers would resolve.
$checkout = [IO.Path]::GetFullPath((Join-Path $PSScriptRoot '..\..\..'))
. (Join-Path $checkout 'dev\ss-review\evals\lib\SelfReviewEvidence.ps1')
if (-not $env:SS_REVIEW_E2E_CHECKOUT -or
    -not [IO.Path]::IsPathFullyQualified($env:SS_REVIEW_E2E_CHECKOUT) -or
    -not (Test-ReviewPathIdentity $checkout $env:SS_REVIEW_E2E_CHECKOUT) -or
    -not (Test-ReviewPathIdentity $checkout (Get-Location).ProviderPath)) {
    throw 'Set SS_REVIEW_E2E_CHECKOUT to this active checkout and run from the checkout root; see grader help.'
}
if ($Preflight -and -not [string]::IsNullOrEmpty($env:COPILOT_CUSTOM_INSTRUCTIONS_DIRS)) {
    throw 'This trial requires no external instruction roots.'
}
if (-not $env:CARGO_TARGET_DIR -or -not [IO.Path]::IsPathFullyQualified($env:CARGO_TARGET_DIR)) {
    throw 'Set CARGO_TARGET_DIR to the absolute OS-temp build directory for this checkout.'
}
if (-not (Test-ReviewPathWithin -Root ([IO.Path]::GetTempPath()) -Path $env:CARGO_TARGET_DIR) -or
    (Test-ReviewPathIdentity ([IO.Path]::GetTempPath()) $env:CARGO_TARGET_DIR)) {
    throw 'The checkout build must be in a private directory under the OS temp root.'
}
$utility = (Get-Command ss-ai -CommandType Application -ErrorAction Stop | Select-Object -First 1).Source
$expectedBin = Join-Path $env:CARGO_TARGET_DIR 'debug'
if (-not (Test-ReviewPathIdentity $expectedBin (Split-Path $utility))) {
    throw "PATH resolves ss-ai outside the declared checkout build: $utility"
}
if ($OneFocus) {
    if (-not $env:SS_REVIEW_ONE_FOCUS_SKILL_ROOT -or
        -not [IO.Path]::IsPathFullyQualified($env:SS_REVIEW_ONE_FOCUS_SKILL_ROOT)) {
        throw 'Set SS_REVIEW_ONE_FOCUS_SKILL_ROOT to the task-specific staged skill root.'
    }
    $temporaryRoot = [IO.Path]::GetFullPath([IO.Path]::GetTempPath())
    $stagedSkillRoot = [IO.Path]::GetFullPath($env:SS_REVIEW_ONE_FOCUS_SKILL_ROOT)
    if (-not (Test-ReviewPathWithin -Root $temporaryRoot -Path $stagedSkillRoot) -or
        (Test-ReviewPathIdentity $temporaryRoot $stagedSkillRoot)) {
        throw 'The staged one-focus skill root must be under the OS temp root.'
    }
    $criterion = Join-Path $checkout 'evals\ss-review\fixtures\e2e\one-focus-criterion.md'
    $stagedCriterion = Join-Path $stagedSkillRoot 'focus-areas.md'
    if ((Get-FileHash -LiteralPath $criterion).Hash -cne (Get-FileHash -LiteralPath $stagedCriterion).Hash) {
        throw 'The staged one-focus skill does not contain the evaluator criterion.'
    }
    if (-not $env:SS_REVIEW_ONE_FOCUS_CACHE_DIR -or
        -not [IO.Path]::IsPathFullyQualified($env:SS_REVIEW_ONE_FOCUS_CACHE_DIR)) {
        throw 'Set SS_REVIEW_ONE_FOCUS_CACHE_DIR to the caller-owned OS-temp cache directory.'
    }
    $script:OneFocusCacheDirectory = [IO.Path]::GetFullPath($env:SS_REVIEW_ONE_FOCUS_CACHE_DIR)
    if (-not (Test-ReviewPathWithin -Root $temporaryRoot -Path $script:OneFocusCacheDirectory) -or
        (Test-ReviewPathIdentity $temporaryRoot $script:OneFocusCacheDirectory)) {
        throw 'The one-focus cache must be in a private directory under the OS temp root.'
    }
    if (Test-ReviewPathWithin -Root $checkout -Path $script:OneFocusCacheDirectory) {
        throw 'The one-focus cache must not be inside the checkout.'
    }
}
if ($Preflight) {
    Write-Output "Using checkout $checkout and utility $utility. Native task capabilities and the temporary Waza workspace require runtime verification."
    return
}

function Assert-SameContent {
    param([string] $Expected, [string] $Actual)
    if ((Get-FileHash -LiteralPath $Expected).Hash -cne (Get-FileHash -LiteralPath $Actual).Hash) {
        throw "Content differs from expected: $Actual"
    }
}

# The E2E workflow permits one native worker turn and no replacement attempts.
function Assert-SingleAttemptWorkerOutputs {
    [CmdletBinding(PositionalBinding = $false)]
    param([Parameter(Mandatory)][hashtable[]] $Items)

    foreach ($item in $Items) {
        $outputDirectory = [string]$item.outputDirectory
        $assignments = @(Get-ChildItem -LiteralPath $outputDirectory -Directory `
                -Filter '.attempt-*-assignment' -Force -ErrorAction SilentlyContinue)
        $attempts = @(Get-ChildItem -LiteralPath $outputDirectory -File `
                -Filter 'attempt-*.json' -ErrorAction SilentlyContinue)
        if ($assignments.Count -ne 1 -or
            $assignments[0].Name -cne '.attempt-1-assignment' -or
            $attempts.Count -ne 1 -or
            $attempts[0].Name -cne 'attempt-1.json') {
            throw 'A review worker retained more than its first native attempt.'
        }
        if (-not [IO.File]::Exists(
                (Join-Path $assignments[0].FullName 'assignment.json')
            )) {
            throw 'A review worker attempt lacks its prepared assignment.'
        }
    }
}

$workspace = $env:WAZA_WORKSPACE_DIR
if (-not (Test-ReviewPathWithin -Root ([IO.Path]::GetTempPath()) -Path $workspace) -or
    (Test-ReviewPathIdentity ([IO.Path]::GetTempPath()) $workspace)) {
    throw 'Expected the task workspace under the OS temp root.'
}
$state = Join-Path $workspace 'review-state'
if ($OneFocus) {
    Assert-ReviewCacheLocation -CacheDirectory $script:OneFocusCacheDirectory -State $state
    Assert-OneFocusReviewEvidence -Workspace $workspace -State $state `
        -SkillRoot $stagedSkillRoot `
        -Criterion (Join-Path $checkout 'evals\ss-review\fixtures\e2e\one-focus-criterion.md')
} else {
    Assert-ReviewCacheLocation -CacheDirectory (Join-Path $workspace 'focus-area-cache') -State $state
}
$manifest = Join-Path $state 'review-work\manifest.json'
if (-not (Test-Path -LiteralPath $manifest -PathType Leaf)) {
    throw 'No review-work manifest: inspect the transcript for a capability blocker or incomplete run.'
}
$context = Get-Content -Raw -LiteralPath $env:WAZA_GRADING_CONTEXT | ConvertFrom-Json -AsHashtable
$sealedDecisionsSha256 = Get-ValidatedReviewFilterSeal `
    -Utility $utility -ManifestPath (Join-Path $state 'review-filter\manifest.json')
Assert-ReviewFilterHandoff -State $state -Events $context.tool_events `
    -SealedDecisionsSha256 $sealedDecisionsSha256
if ($OneFocus) {
    Assert-OneFocusInitializationReceipt -Events $context.tool_events
    Assert-OneFocusToolRoots -Events $context.tool_events `
        -OrdinarySkillRoot (Join-Path $checkout 'skills\ss-review')
}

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
$overviewPath = Join-Path $state 'content-overview.md'
if (-not (Test-Path -LiteralPath $overviewPath -PathType Leaf)) {
    throw 'The delivered overview is missing.'
}
$overviewEncoding = [Text.UTF8Encoding]::new($false, $true)
$overview = $overviewEncoding.GetString([IO.File]::ReadAllBytes($overviewPath))
if ([string]::IsNullOrWhiteSpace($overview)) {
    throw 'The delivered overview is empty.'
}
$manifestData = Get-Content -Raw -LiteralPath $manifest | ConvertFrom-Json
$reviewManifest = Get-Content -Raw -LiteralPath $manifest | ConvertFrom-Json -AsHashtable
$reviewItems = @(
    $reviewManifest.reviewers | Where-Object dispatch -ceq 'review'
)
$writeupManifest = Get-Content -Raw -LiteralPath (
    [string]$reviewManifest.writeupManifestPath
) | ConvertFrom-Json -AsHashtable
Assert-SingleAttemptWorkerOutputs -Items @($reviewItems + @($writeupManifest.items))
Assert-ReviewWorkerTurnZeroAcceptance -Events $context.tool_events `
    -Manifest $reviewManifest -WriteupManifest $writeupManifest
$artifactDirectory = if (@($manifestData.reviewers).Count -gt 0 -and
    -not [string]::IsNullOrWhiteSpace([string] $manifestData.reviewers[0].artifactPath)) {
    Split-Path -Parent ([string] $manifestData.reviewers[0].artifactPath)
} else {
    Join-Path $state 'findings'
}
$coverage = & $utility workflow validate-review-work --artifact-directory $artifactDirectory --manifest-path $manifest |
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
Assert-ReviewPhaseDispatch -Events $context.tool_events
$delivery = Get-ReviewTerminalMessage -Transcript $context.transcript
Assert-ReviewDelivery -Response $delivery -State $state -Findings $artifact.findings -AuditIds $classification.auditFindingIds
# Re-render outside the reviewed artifacts: title-only or stale reports must not pass.
$check = Join-Path $workspace ([IO.Path]::GetRandomFileName())
$null = New-Item -ItemType Directory -Path $check
try {
    $expected = & $utility workflow prepare-markdown --path $findingsPath --policy-decisions-path $decisionsPath --destination tracker --output-directory $check --combined-path (Join-Path $check 'combined.md') |
        ConvertFrom-Json
    Assert-SameContent -Expected $expected.combinedPath -Actual (Join-Path $state 'self-review-findings.md')
    foreach ($item in $expected.findings) {
        Assert-SameContent -Expected $item.path -Actual (Join-Path $state "self-review-rendered\$($item.findingId).md")
    }
    Assert-ReviewLowConfidenceWarnings `
        -CombinedPath (Join-Path $state 'self-review-findings.md') `
        -RenderedDirectory (Join-Path $state 'self-review-rendered') `
        -Findings $artifact.findings `
        -AuditIds $classification.auditFindingIds
} finally {
    Remove-Item -Recurse -Force -LiteralPath $check
}

Assert-DayPassFindings -Findings $artifact.findings
Write-Output "Local review delivery and fixture checks passed; $(@($classification.auditFindingIds).Count) findings remain unaudited."
