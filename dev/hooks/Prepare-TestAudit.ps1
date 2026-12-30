#Requires -Version 7.6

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
$ssAi = Join-Path $target 'debug/ss-ai.exe'
if (-not (Test-Path -LiteralPath $ssAi)) { $ssAi = Join-Path $target 'debug/ss-ai' }
Remove-Item -LiteralPath $cache -Recurse -Force -ErrorAction SilentlyContinue
New-Item -ItemType Directory -Path $cache -Force | Out-Null
Set-Content -LiteralPath (Join-Path $cache '.gitignore') -Value "*`n!.gitignore"

function Initialize-AuditFixture {
    param([string]$Source, [string]$Destination, [string[]]$Queries)
    New-Item -ItemType Directory -Path (Split-Path $Destination -Parent) -Force | Out-Null
    Copy-Item -LiteralPath $Source -Destination $Destination -Recurse
    & git -C (Join-Path $Destination 'repository') init --quiet
    & git -C (Join-Path $Destination 'repository') config user.email fixture@example.invalid
    & git -C (Join-Path $Destination 'repository') config user.name Fixture
    & git -C (Join-Path $Destination 'repository') add --all
    $env:GIT_AUTHOR_DATE = '2026-01-01T00:00:00Z'
    $env:GIT_COMMITTER_DATE = '2026-01-01T00:00:00Z'
    & git -C (Join-Path $Destination 'repository') commit -m fixture --quiet
    Remove-Item Env:GIT_AUTHOR_DATE, Env:GIT_COMMITTER_DATE
    $state = Join-Path $Destination 'state'
    & $ssAi test-audit initialize --repository-path (Join-Path $Destination 'repository') --contract-profile-path (Join-Path $Destination 'contract-profile.json') --state-directory $state | Out-Null
    & $ssAi test-audit next-batch --state-directory $state --output-path (Join-Path $Destination 'next-batch.json') | Out-Null
    & $ssAi test-audit search --state-directory $state --query $Queries[0] --query $Queries[1] | Set-Content -LiteralPath (Join-Path $Destination 'search-results.json')
    & $ssAi test-audit review-candidates --state-directory $state --output-path (Join-Path $Destination 'candidates-000.json') --count 1 | Out-Null
    $checkpoint = Get-Content -LiteralPath (Join-Path $Destination 'audit-checkpoint.template.json') -Raw | ConvertFrom-Json
    $inventory = Get-Content -LiteralPath (Join-Path $state 'inventory.json') -Raw | ConvertFrom-Json
    $checkpoint.auditId = $inventory.auditId
    $checkpoint.lastReceiptPath = 'candidates-000.json'
    $checkpoint | ConvertTo-Json -Depth 20 | Set-Content -LiteralPath (Join-Path $Destination 'audit-checkpoint.json')
}

foreach ($name in @('continue-after-checkpoint', 'stop-on-missing-test')) {
    Initialize-AuditFixture -Source (Join-Path $fixtures "continuation/$name") -Destination (Join-Path $cache "continuation/$name") -Queries @('billing values', 'billing total')
}

$semantic = Join-Path $cache 'workflow'
Initialize-AuditFixture -Source (Join-Path $fixtures 'workflow') -Destination $semantic -Queries @('emit parse preserves ordered values', 'emitter nonempty parseable spelling')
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
$stopInventory.tests = @($stopInventory.tests | Where-Object name -ne 'rejects_negative_amount')
$stopInventory | ConvertTo-Json -Depth 100 | Set-Content -LiteralPath $stopInventoryPath
