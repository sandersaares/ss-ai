#Requires -Version 7.6

<#
.SYNOPSIS
Prepares completed Phase 0–2 state for the ss-review Phase 3 evaluation.

.DESCRIPTION
The before_run hook in evals/ss-review/workflow.eval.yaml drives the real
ss-ai workflow through source preparation, inventory filtering, reviewer
detection, and writeup production. This leaves
evals/ss-review/tasks/stages/phase3-deduplication-and-adjudication.yaml to
exercise only native Phase 3 deduplication and adjudication. The generated state
is checked against evals/ss-review/expectations/phase3-deduplication-and-adjudication.json.

.EXAMPLE
pwsh -NoProfile -NonInteractive -File dev/hooks/Prepare-ReviewPhase3.ps1

Runs the hook after the workflow eval has built the ss-ai binary.
#>
[CmdletBinding(PositionalBinding = $false)]
param()

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $true

$root = Split-Path -Parent (Split-Path -Parent $PSScriptRoot)
$fixture = Join-Path $root 'evals/ss-review/fixtures/stages/phase3-deduplication-and-adjudication'
$output = Join-Path $root 'evals/ss-review/fixtures/.eval-cache/stages/phase3-deduplication-and-adjudication'
$target = if ($env:CARGO_TARGET_DIR) { $env:CARGO_TARGET_DIR } else { Join-Path $root 'target' }
if (-not [IO.Path]::IsPathRooted($target)) { $target = Join-Path $root $target }
# Use Cargo's default unoptimized dev profile built by the preceding before_run
# cargo build in evals/ss-review/workflow.eval.yaml. Fixture setup runs briefly
# on small inputs, so skipping release-mode rebuilds during local iteration
# outweighs runtime overhead and keeps debug assertions active. Accept either
# platform executable suffix.
$ssAi = Join-Path $target 'debug/ss-ai.exe'
if (-not (Test-Path -LiteralPath $ssAi)) { $ssAi = Join-Path $target 'debug/ss-ai' }

# Clear the generated cache rather than layering a new run onto prior native
# state; the evaluator must observe one deterministic fixture lineage.
Remove-Item -LiteralPath $output -Recurse -Force -ErrorAction SilentlyContinue
Copy-Item -LiteralPath $fixture -Destination $output -Recurse
$state = Join-Path $output 'review-state'
Copy-Item -LiteralPath (Join-Path $fixture 'inputs/scope.md') -Destination (Join-Path $state 'scope.md')
Copy-Item -LiteralPath (Join-Path $fixture 'inputs/references.md') -Destination (Join-Path $state 'references.md')
Set-Content -LiteralPath (Join-Path $output 'review-state-path.txt') -Value $state
New-Item -ItemType Directory -Path (Join-Path $state 'findings') -Force | Out-Null

# Execute the production Phase 0–2 commands so this setup does not manufacture
# artifacts around contracts the review implementation itself owns.
& $ssAi workflow prepare-source --session-state $state --kind directorySnapshot --source-root (Join-Path $output 'subject') | Out-Null
& $ssAi workflow build-file-inventory --session-state $state --mode existing-state --output-path (Join-Path $state 'file-inventory.json') --replace | Out-Null
& $ssAi workflow group-file-inventory --inventory-path (Join-Path $state 'file-inventory.json') --output-path (Join-Path $state 'file-groups.json') --replace | Out-Null
$filter = & $ssAi workflow create-review-filter --session-state $state --scope-path (Join-Path $state 'scope.md') --overview-path (Join-Path $state 'content-overview.md') --inventory-path (Join-Path $state 'file-inventory.json') --file-groups-path (Join-Path $state 'file-groups.json') --focus-area-directory (Join-Path $state 'focus-areas') --repository-root (Join-Path $output 'subject') --output-directory (Join-Path $state 'review-filter') | ConvertFrom-Json
# The upper-bound batch size is large enough to dispatch every fixture filter
# group in one pass.
$workers = & $ssAi workflow prepare-filter-workers --manifest-path $filter.manifestPath --session-state $state --skill-root (Join-Path $root 'skills/ss-review') --count 10 | ConvertFrom-Json
$decisionTemplate = Get-Content -LiteralPath (Join-Path $fixture 'inputs/filter-decision.json') -Raw | ConvertFrom-Json
foreach ($worker in $workers.items) {
    $assignment = Get-Content -LiteralPath $worker.assignmentPath -Raw | ConvertFrom-Json
    # Deep-copy the fixture before adding worker identity, using a defensive
    # ConvertTo-Json depth above PowerShell's default so nested JSON objects
    # are not truncated during the copy or write.
    $decision = $decisionTemplate | ConvertTo-Json -Depth 20 | ConvertFrom-Json
    $decision | Add-Member groupId $worker.groupId
    $decision | ConvertTo-Json -Depth 20 | Set-Content -LiteralPath $assignment.outputPath
    & $ssAi workflow record-filter-decision --manifest-path $filter.manifestPath --assignment-path $worker.assignmentPath --decision-path $assignment.outputPath | Out-Null
}
& $ssAi workflow validate-review-filter --manifest-path $filter.manifestPath --seal | Out-Null
# The grouping limit is a fixture-setup partition bound.
$work = & $ssAi workflow create-review-work --filter-manifest-path $filter.manifestPath --artifact-directory (Join-Path $state 'findings') --output-directory (Join-Path $state 'review-work') --max-groups-per-reviewer 2 | ConvertFrom-Json
$reviewers = & $ssAi workflow prepare-review-workers --manifest-path $work.manifestPath --session-state $state --skill-root (Join-Path $root 'skills/ss-review') | ConvertFrom-Json
$detectionTemplate = Get-Content -LiteralPath (Join-Path $fixture 'inputs/detection-draft.json') -Raw | ConvertFrom-Json
foreach ($reviewer in $reviewers.items) {
    $assignment = Get-Content -LiteralPath $reviewer.assignmentPath -Raw | ConvertFrom-Json
    # Use a defensive ConvertTo-Json depth above PowerShell's default so the
    # nested detection draft remains intact during the deep copy and write.
    $draft = $detectionTemplate | ConvertTo-Json -Depth 20 | ConvertFrom-Json
    $draft | Add-Member reviewerId $reviewer.reviewerId
    $draft | ConvertTo-Json -Depth 20 | Set-Content -LiteralPath $assignment.outputPath
}
& $ssAi workflow aggregate-review-phase --phase detection --manifest-path $work.manifestPath | Out-Null
& $ssAi workflow validate-review-work --phase detection --manifest-path $work.manifestPath --artifact-directory (Join-Path $state 'findings') | Out-Null
# The writeup count matches the ordered details in
# evals/ss-review/fixtures/stages/phase3-deduplication-and-adjudication/inputs/writeup-drafts.json.
$writeups = & $ssAi workflow prepare-writeup-workers --manifest-path $work.manifestPath --session-state $state --skill-root (Join-Path $root 'skills/ss-review') --count 3 | ConvertFrom-Json
$details = @(Get-Content -LiteralPath (Join-Path $fixture 'inputs/writeup-drafts.json') -Raw | ConvertFrom-Json)
for ($index = 0; $index -lt $writeups.items.Count; $index++) {
    $assignment = Get-Content -LiteralPath $writeups.items[$index].assignmentPath -Raw | ConvertFrom-Json
    $detail = $details[$index]
    # The ordered details come from writeup-drafts.json, and the schema shape
    # (schemaVersion and the line-anchor structure) follows
    # skills/ss-review/schemas/workflow-data.schema.json. The anchor path comes
    # from
    # evals/ss-review/fixtures/stages/phase3-deduplication-and-adjudication/inputs/detection-draft.json.
    @{
        schemaVersion = 1
        finding = @{
            title = $detail.title; description = $detail.description; reasoning = $detail.reasoning
            consequence = $detail.consequence; recommendedAction = $detail.recommendedAction
            references = @(); impactedLocations = @()
            anchor = @{ kind = 'line'; path = 'src/cache.rs'; startLine = $detail.line; endLine = $detail.line; side = 'right' }
        }
    } | ConvertTo-Json -Depth 20 | Set-Content -LiteralPath $assignment.outputPath
}
& $ssAi workflow aggregate-review-phase --phase writeups --manifest-path $work.manifestPath | Out-Null
& $ssAi workflow validate-review-work --phase writeups --manifest-path $work.manifestPath --artifact-directory (Join-Path $state 'findings') | Out-Null
