#Requires -Version 7.6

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
$ssAi = Join-Path $target 'debug/ss-ai.exe'
if (-not (Test-Path -LiteralPath $ssAi)) { $ssAi = Join-Path $target 'debug/ss-ai' }

Remove-Item -LiteralPath $output -Recurse -Force -ErrorAction SilentlyContinue
Copy-Item -LiteralPath $fixture -Destination $output -Recurse
$state = Join-Path $output 'review-state'
Copy-Item -LiteralPath (Join-Path $fixture 'inputs/scope.md') -Destination (Join-Path $state 'scope.md')
Copy-Item -LiteralPath (Join-Path $fixture 'inputs/references.md') -Destination (Join-Path $state 'references.md')
Set-Content -LiteralPath (Join-Path $output 'review-state-path.txt') -Value $state
New-Item -ItemType Directory -Path (Join-Path $state 'findings') -Force | Out-Null

& $ssAi workflow prepare-source --session-state $state --kind directorySnapshot --source-root (Join-Path $output 'subject') | Out-Null
& $ssAi workflow build-file-inventory --session-state $state --mode existing-state --output-path (Join-Path $state 'file-inventory.json') --replace | Out-Null
& $ssAi workflow group-file-inventory --inventory-path (Join-Path $state 'file-inventory.json') --output-path (Join-Path $state 'file-groups.json') --replace | Out-Null
$filter = & $ssAi workflow create-review-filter --session-state $state --scope-path (Join-Path $state 'scope.md') --overview-path (Join-Path $state 'content-overview.md') --inventory-path (Join-Path $state 'file-inventory.json') --file-groups-path (Join-Path $state 'file-groups.json') --focus-area-directory (Join-Path $state 'focus-areas') --repository-root (Join-Path $output 'subject') --output-directory (Join-Path $state 'review-filter') | ConvertFrom-Json
$workers = & $ssAi workflow prepare-filter-workers --manifest-path $filter.manifestPath --session-state $state --skill-root (Join-Path $root 'skills/ss-review') --count 10 | ConvertFrom-Json
$decisionTemplate = Get-Content -LiteralPath (Join-Path $fixture 'inputs/filter-decision.json') -Raw | ConvertFrom-Json
foreach ($worker in $workers.items) {
    $assignment = Get-Content -LiteralPath $worker.assignmentPath -Raw | ConvertFrom-Json
    $decision = $decisionTemplate | ConvertTo-Json -Depth 20 | ConvertFrom-Json
    $decision | Add-Member groupId $worker.groupId
    $decision | ConvertTo-Json -Depth 20 | Set-Content -LiteralPath $assignment.outputPath
    & $ssAi workflow record-filter-decision --manifest-path $filter.manifestPath --assignment-path $worker.assignmentPath --decision-path $assignment.outputPath | Out-Null
}
& $ssAi workflow validate-review-filter --manifest-path $filter.manifestPath --seal | Out-Null
$work = & $ssAi workflow create-review-work --filter-manifest-path $filter.manifestPath --artifact-directory (Join-Path $state 'findings') --output-directory (Join-Path $state 'review-work') --max-groups-per-reviewer 2 | ConvertFrom-Json
$reviewers = & $ssAi workflow prepare-review-workers --manifest-path $work.manifestPath --session-state $state --skill-root (Join-Path $root 'skills/ss-review') | ConvertFrom-Json
$detectionTemplate = Get-Content -LiteralPath (Join-Path $fixture 'inputs/detection-draft.json') -Raw | ConvertFrom-Json
foreach ($reviewer in $reviewers.items) {
    $assignment = Get-Content -LiteralPath $reviewer.assignmentPath -Raw | ConvertFrom-Json
    $draft = $detectionTemplate | ConvertTo-Json -Depth 20 | ConvertFrom-Json
    $draft | Add-Member reviewerId $reviewer.reviewerId
    $draft | ConvertTo-Json -Depth 20 | Set-Content -LiteralPath $assignment.outputPath
}
& $ssAi workflow aggregate-review-phase --phase detection --manifest-path $work.manifestPath | Out-Null
& $ssAi workflow validate-review-work --phase detection --manifest-path $work.manifestPath --artifact-directory (Join-Path $state 'findings') | Out-Null
$writeups = & $ssAi workflow prepare-writeup-workers --manifest-path $work.manifestPath --session-state $state --skill-root (Join-Path $root 'skills/ss-review') --count 3 | ConvertFrom-Json
$details = @(Get-Content -LiteralPath (Join-Path $fixture 'inputs/writeup-drafts.json') -Raw | ConvertFrom-Json)
for ($index = 0; $index -lt $writeups.items.Count; $index++) {
    $assignment = Get-Content -LiteralPath $writeups.items[$index].assignmentPath -Raw | ConvertFrom-Json
    $detail = $details[$index]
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
