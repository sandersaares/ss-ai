#Requires -Version 7.6

<#
.SYNOPSIS
Prepares deterministic fixtures for the ss-test-audit workflow lane.

.DESCRIPTION
The before_run hook in evals/ss-test-audit/workflow.eval.yaml creates isolated
native test-audit states for continuation and semantic-boundary tasks. It is
consumed by the task YAML files under evals/ss-test-audit/tasks and checked by
the corresponding expectation files under evals/ss-test-audit/expectations.

.EXAMPLE
pwsh -NoProfile -NonInteractive -File dev/hooks/Prepare-TestAudit.ps1

Runs the fixture hook after the workflow eval has built the ss-ai binary.
#>
[CmdletBinding(PositionalBinding = $false)]
param()

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $true

$root = Split-Path -Parent (Split-Path -Parent $PSScriptRoot)
$fixtures = Join-Path $root 'evals/ss-test-audit/fixtures'
$cache = Join-Path $fixtures '.eval-cache'
$target = if ($env:CARGO_TARGET_DIR) { $env:CARGO_TARGET_DIR } else { Join-Path $root 'target' }
if (-not [IO.Path]::IsPathRooted($target)) { $target = Join-Path $root $target }
# Use Cargo's default unoptimized dev profile built by the preceding before_run
# cargo build in evals/ss-test-audit/workflow.eval.yaml. Fixture setup runs
# briefly on small repos, so skipping release-mode rebuilds during local
# iteration outweighs runtime overhead and keeps debug assertions active.
# Accept either platform executable suffix.
$ssAi = Join-Path $target 'debug/ss-ai.exe'
if (-not (Test-Path -LiteralPath $ssAi)) { $ssAi = Join-Path $target 'debug/ss-ai' }
Remove-Item -LiteralPath $cache -Recurse -Force -ErrorAction SilentlyContinue
New-Item -ItemType Directory -Path $cache -Force | Out-Null
# Keep generated audit state untracked while retaining the cache directory in
# source-control-visible fixture layouts; the task YAML files point into this
# deterministic cache.
Set-Content -LiteralPath (Join-Path $cache '.gitignore') -Value "*`n!.gitignore"

<#
.SYNOPSIS
Creates one native test-audit fixture from a checked-in source tree.

.DESCRIPTION
Copies a fixture, creates its synthetic repository commit, initializes the
production test-audit state, captures the first batch and search results, and
builds a checkpoint from the fixture template. The fixed inputs make audit and
snapshot identities reproducible for the continuation and semantic expectations.

.PARAMETER Source
Checked-in fixture root containing a repository and audit templates.

.PARAMETER Destination
Disposable cache destination used by the corresponding evaluation task.

.PARAMETER Queries
Ordered repository search terms required by the task's fixture and expectation.

.EXAMPLE
Initialize-AuditFixture -Source $source -Destination $destination -Queries @($firstQuery, $secondQuery)

Creates one prepared task workspace.
#>
function Initialize-AuditFixture {
    param([string]$Source, [string]$Destination, [string[]]$Queries)
    New-Item -ItemType Directory -Path (Split-Path $Destination -Parent) -Force | Out-Null
    Copy-Item -LiteralPath $Source -Destination $Destination -Recurse
    & git -C (Join-Path $Destination 'repository') init --quiet
    # Set a synthetic author identity so commits do not depend on host
    # user.name/user.email settings.
    & git -C (Join-Path $Destination 'repository') config user.email fixture@example.invalid
    & git -C (Join-Path $Destination 'repository') config user.name Fixture
    & git -C (Join-Path $Destination 'repository') add --all
    # Pin author and committer time before the fixture commit. The resulting
    # commit SHA participates in the audit and snapshot identities asserted by
    # evals/ss-test-audit/expectations/semantic-evidence-boundaries.json.
    $env:GIT_AUTHOR_DATE = '2026-01-01T00:00:00Z'
    $env:GIT_COMMITTER_DATE = '2026-01-01T00:00:00Z'
    & git -C (Join-Path $Destination 'repository') commit -m fixture --quiet
    Remove-Item Env:GIT_AUTHOR_DATE, Env:GIT_COMMITTER_DATE
    $state = Join-Path $Destination 'state'
    & $ssAi test-audit initialize --repository-path (Join-Path $Destination 'repository') --contract-profile-path (Join-Path $Destination 'contract-profile.json') --state-directory $state | Out-Null
    & $ssAi test-audit next-batch --state-directory $state --output-path (Join-Path $Destination 'next-batch.json') | Out-Null
    # The queries target terms in each fixture repository's docs and contracts,
    # populating search-results.json with the ordered task evidence.
    & $ssAi test-audit search --state-directory $state --query $Queries[0] --query $Queries[1] | Set-Content -LiteralPath (Join-Path $Destination 'search-results.json')
    # The initial receipt filename is defined by
    # evals/ss-test-audit/tasks/continuation/continue-after-checkpoint.yaml,
    # evals/ss-test-audit/tasks/continuation/stop-on-missing-test.yaml, and
    # audit-checkpoint.template.json in each fixture. The next-page continuation
    # check is defined by
    # evals/ss-test-audit/expectations/continue-after-checkpoint.json.
    & $ssAi test-audit review-candidates --state-directory $state --output-path (Join-Path $Destination 'candidates-000.json') --count 1 | Out-Null
    $checkpoint = Get-Content -LiteralPath (Join-Path $Destination 'audit-checkpoint.template.json') -Raw | ConvertFrom-Json
    $inventory = Get-Content -LiteralPath (Join-Path $state 'inventory.json') -Raw | ConvertFrom-Json
    $checkpoint.auditId = $inventory.auditId
    $checkpoint.lastReceiptPath = 'candidates-000.json'
    # Use a defensive ConvertTo-Json depth above PowerShell's default so nested
    # checkpoint content is not truncated.
    $checkpoint | ConvertTo-Json -Depth 20 | Set-Content -LiteralPath (Join-Path $Destination 'audit-checkpoint.json')
}

# These continuation names are the task-context directories declared in the
# YAML files under evals/ss-test-audit/tasks/continuation.
foreach ($name in @('continue-after-checkpoint', 'stop-on-missing-test')) {
    Initialize-AuditFixture -Source (Join-Path $fixtures "continuation/$name") -Destination (Join-Path $cache "continuation/$name") -Queries @('billing values', 'billing total')
}

$semantic = Join-Path $cache 'workflow'
Initialize-AuditFixture -Source (Join-Path $fixtures 'workflow') -Destination $semantic -Queries @('emit parse preserves ordered values', 'emitter nonempty parseable spelling')
# The semantic task deliberately exposes stable input paths beneath one
# directory while native state remains under that directory's semantic subtree;
# its task YAML and evals/ss-test-audit/expectations/semantic-evidence-boundaries.json
# verify every relocated path and schema copy.
New-Item -ItemType Directory -Path (Join-Path $semantic 'semantic') -Force | Out-Null
Move-Item -LiteralPath (Join-Path $semantic 'next-batch.json') -Destination (Join-Path $semantic 'semantic/semantic-batch.json')
Move-Item -LiteralPath (Join-Path $semantic 'next-batch.json.txt') -Destination (Join-Path $semantic 'semantic/semantic-batch-display.md')
Move-Item -LiteralPath (Join-Path $semantic 'search-results.json') -Destination (Join-Path $semantic 'semantic/semantic-search-results.json')
Move-Item -LiteralPath (Join-Path $semantic 'state') -Destination (Join-Path $semantic 'semantic/state')
Copy-Item -LiteralPath (Join-Path $root 'skills/ss-test-audit/schemas/compact-submission.schema.json') -Destination $semantic
Copy-Item -LiteralPath (Join-Path $root 'skills/ss-test-audit/schemas/summary.schema.json') -Destination $semantic
Copy-Item -LiteralPath (Join-Path $root 'skills/ss-test-audit/schemas/details.schema.json') -Destination $semantic

$stopInventoryPath = Join-Path $cache 'continuation/stop-on-missing-test/state/inventory.json'
$stopInventory = Get-Content -LiteralPath $stopInventoryPath -Raw | ConvertFrom-Json
# Remove the runner-only row named at
# /discoveryCrossCheck/confirmedMissingTests/0/testName in
# evals/ss-test-audit/expectations/stop-on-missing-test.json so independent
# discovery proves the required missing-test stopping condition. Use a higher
# defensive ConvertTo-Json depth than the checkpoint write so the full
# inventory record is preserved without truncation.
$stopInventory.tests = @($stopInventory.tests | Where-Object name -ne 'rejects_negative_amount')
$stopInventory | ConvertTo-Json -Depth 100 | Set-Content -LiteralPath $stopInventoryPath
