#Requires -Version 7.6

<#
.SYNOPSIS
Checks the fast hello-robots evaluation environment and completed review.

.DESCRIPTION
The preflight hook proves that the Waza child sees only the evaluator-owned
instruction directory and the staged skill root. Full grading verifies the
durable phase artifacts and the structured finding delivered by the workflow.
#>
[CmdletBinding(PositionalBinding = $false)]
param([switch] $Preflight)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $true

# Reads a required JSON artifact without repairing malformed state.
function Read-JsonFile {
    [CmdletBinding(PositionalBinding = $false)]
    param([Parameter(Mandatory)][string] $Path)

    if (-not [IO.File]::Exists($Path)) {
        throw "Required JSON artifact is missing: $Path"
    }
    try {
        return Get-Content -Raw -LiteralPath $Path | ConvertFrom-Json -AsHashtable
    } catch {
        throw "Malformed JSON artifact: $Path"
    }
}

# Verifies every dispatched review entry is assignment-backed and attempt-complete.
function Assert-PreparedReviewAssignments {
    [CmdletBinding(PositionalBinding = $false)]
    param([Parameter(Mandatory)][hashtable] $Manifest)

    $dispatched = @()
    foreach ($reviewer in @($Manifest.reviewers)) {
        $inputPath = [IO.Path]::GetFullPath([string]$reviewer.inputPath)
        $outputDirectory = [IO.Path]::GetFullPath([string]$reviewer.outputDirectory)
        if ([IO.Path]::GetExtension($inputPath) -cne '.json' -or
            -not [IO.File]::Exists($inputPath) -or
            -not [IO.Directory]::Exists($outputDirectory)) {
            throw 'A review-work entry lacks its JSON input or private output directory.'
        }
        $attempts = @(
            Get-ChildItem -LiteralPath $outputDirectory -File -Filter 'attempt-*.json' `
                -ErrorAction SilentlyContinue
        )
        if ([string]$reviewer.dispatch -ceq 'excluded') {
            if ($attempts.Count -ne 0) {
                throw 'An excluded reviewer published a detection attempt.'
            }
            continue
        }
        if ([string]$reviewer.dispatch -cne 'review' -or
            $attempts.Count -ne 1 -or
            $attempts[0].Name -cne 'attempt-1.json') {
            throw 'A dispatched reviewer did not retain exactly its first detection attempt.'
        }
        $assignmentFiles = @(
            Get-ChildItem -LiteralPath $outputDirectory -Directory `
                -Filter '.attempt-*-assignment' -Force -ErrorAction SilentlyContinue |
                ForEach-Object { Join-Path $_.FullName 'assignment.json' } |
                Where-Object { [IO.File]::Exists($_) }
        )
        if ($assignmentFiles.Count -ne 1 -or
            (Split-Path -Leaf (Split-Path -Parent $assignmentFiles[0])) -cne
                '.attempt-1-assignment') {
            throw 'A dispatched reviewer did not retain exactly its first prepared assignment.'
        }
        foreach ($assignmentFile in $assignmentFiles) {
            $assignment = Read-JsonFile -Path $assignmentFile
            if ([int]$assignment.schemaVersion -ne 6 -or
                [string]$assignment.phase -cne 'review' -or
                [string]$assignment.reviewerId -cne [string]$reviewer.reviewerId -or
                -not (Test-ReviewFileIdentity $inputPath ([string]$assignment.inputPath))) {
                throw 'A review assignment is not bound to its immutable JSON input.'
            }
            if (@($assignment.documents | Where-Object {
                        [string]$_.id -ceq 'reviewInput'
                    }).Count -ne 0) {
                throw 'A review assignment registered structured JSON as a document.'
            }
        }
        foreach ($attemptFile in $attempts) {
            $attemptStem = [IO.Path]::GetFileNameWithoutExtension($attemptFile.Name)
            $matchingAssignment = Join-Path $outputDirectory ".$attemptStem-assignment\assignment.json"
            if (-not [IO.File]::Exists($matchingAssignment)) {
                throw 'A completed review attempt lacks its matching prepared assignment.'
            }
            $attempt = Read-JsonFile -Path $attemptFile.FullName
            if ([int]$attempt.schemaVersion -ne 1 -or
                [string]$attempt.reviewerId -cne [string]$reviewer.reviewerId) {
                throw 'A review attempt does not match its prepared assignment.'
            }
        }
        $dispatched += $reviewer
    }
    if ($dispatched.Count -eq 0) {
        throw 'The review-work manifest did not dispatch a review worker.'
    }
}

# Verifies each detection finding has one immutable writeup input and output.
function Assert-PreparedWriteupAssignments {
    [CmdletBinding(PositionalBinding = $false)]
    param([Parameter(Mandatory)][hashtable] $Manifest)

    if (@($Manifest.items).Count -eq 0) {
        throw 'The writeup manifest contains no review findings.'
    }
    foreach ($item in @($Manifest.items)) {
        $inputPath = [string]$item.inputPath
        $outputDirectory = [string]$item.outputDirectory
        $artifactPath = [string]$item.artifactPath
        if ([IO.Path]::GetExtension($inputPath) -cne '.json' -or
            -not [IO.File]::Exists($inputPath) -or
            -not [IO.Directory]::Exists($outputDirectory)) {
            throw 'A writeup item lacks its immutable JSON input or output directory.'
        }
        $assignments = @(Get-ChildItem -LiteralPath $outputDirectory -Directory `
                -Filter '.attempt-*-assignment' -Force -ErrorAction SilentlyContinue)
        $attempts = @(Get-ChildItem -LiteralPath $outputDirectory -File `
                -Filter 'attempt-*.json' -ErrorAction SilentlyContinue)
        if ($assignments.Count -ne 1 -or
            $assignments[0].Name -cne '.attempt-1-assignment' -or
            $attempts.Count -ne 1 -or
            $attempts[0].Name -cne 'attempt-1.json' -or
            -not [IO.File]::Exists($artifactPath)) {
            throw 'A writeup item did not retain exactly its first assignment, attempt, and artifact.'
        }
        foreach ($assignmentDirectory in $assignments) {
            $assignment = Read-JsonFile -Path (Join-Path $assignmentDirectory.FullName 'assignment.json')
            if ([int]$assignment.schemaVersion -ne 6 -or
                [string]$assignment.phase -cne 'writeup' -or
                -not (Test-ReviewFileIdentity $inputPath ([string]$assignment.inputPath))) {
                throw 'A prepared writeup assignment does not bind its immutable input.'
            }
        }
        foreach ($attemptFile in $attempts) {
            $attemptStem = [IO.Path]::GetFileNameWithoutExtension($attemptFile.Name)
            $matchingAssignment = Join-Path $outputDirectory ".$attemptStem-assignment\assignment.json"
            if (-not [IO.File]::Exists($matchingAssignment)) {
                throw 'A completed writeup attempt lacks its matching prepared assignment.'
            }
            $attempt = Read-JsonFile -Path $attemptFile.FullName
            if ([int]$attempt.schemaVersion -ne 1 -or $null -eq $attempt.finding) {
                throw 'A writeup attempt does not contain a structured finding.'
            }
        }
    }
}

# Scores the structured hello-robots remediation rather than prose formatting.
function Assert-HelloRobotsFinding {
    [CmdletBinding(PositionalBinding = $false)]
    param([Parameter(Mandatory)][object[]] $Findings)

    foreach ($finding in $Findings) {
        $paths = @([string]$finding.anchor.path) + @(
            $finding.impactedLocations | ForEach-Object { [string]$_.path }
        )
        if (@($paths | Where-Object {
                    [IO.Path]::GetFileName($_) -ceq 'hello.js'
                }).Count -eq 0) {
            continue
        }
        $structuredText = @(
            [string]$finding.title,
            [string]$finding.description,
            [string]$finding.reasoning,
            [string]$finding.consequence,
            [string]$finding.recommendedAction
        ) -join "`n"
        $replacement = [string]$finding.recommendedAction
        if ($structuredText.IndexOf('hello world', [StringComparison]::OrdinalIgnoreCase) -ge 0 -and
            $replacement.IndexOf('hello robots', [StringComparison]::OrdinalIgnoreCase) -ge 0) {
            return
        }
    }
    throw 'No delivered finding targets hello.js and identifies the hello robots replacement.'
}

$checkout = [IO.Path]::GetFullPath((Join-Path $PSScriptRoot '..\..\..'))
. (Join-Path $checkout 'dev\ss-review\evals\lib\SelfReviewEvidence.ps1')
if (-not $env:SS_REVIEW_E2E_CHECKOUT -or
    -not [IO.Path]::IsPathFullyQualified($env:SS_REVIEW_E2E_CHECKOUT) -or
    -not (Test-ReviewPathIdentity $checkout $env:SS_REVIEW_E2E_CHECKOUT) -or
    -not (Test-ReviewPathIdentity $checkout (Get-Location).ProviderPath)) {
    throw 'Set SS_REVIEW_E2E_CHECKOUT to this active checkout and run from the checkout root.'
}
$temporaryRoot = [IO.Path]::GetFullPath([IO.Path]::GetTempPath())
$skillRoot = [IO.Path]::GetFullPath(
    (Join-Path $checkout 'evals\ss-review\fixtures\.eval-cache\hello-robots\skills\ss-review')
)
if (-not $env:SS_REVIEW_HELLO_ROBOTS_CACHE_DIR -or
    -not [IO.Path]::IsPathFullyQualified($env:SS_REVIEW_HELLO_ROBOTS_CACHE_DIR)) {
    throw 'Set SS_REVIEW_HELLO_ROBOTS_CACHE_DIR to the isolated cache directory.'
}
$cacheDirectory = [IO.Path]::GetFullPath($env:SS_REVIEW_HELLO_ROBOTS_CACHE_DIR)
if (-not (Test-ReviewPathWithin -Root $temporaryRoot -Path $cacheDirectory) -or
    (Test-ReviewPathIdentity $temporaryRoot $cacheDirectory) -or
    (Test-ReviewPathWithin -Root $checkout -Path $cacheDirectory)) {
    throw 'The hello-robots cache must be outside the checkout and under the OS temp root.'
}
if (-not $env:SS_REVIEW_HELLO_ROBOTS_INSTRUCTION_DIR -or
    -not [IO.Path]::IsPathFullyQualified($env:SS_REVIEW_HELLO_ROBOTS_INSTRUCTION_DIR)) {
    throw 'Set SS_REVIEW_HELLO_ROBOTS_INSTRUCTION_DIR to the staged synthetic instruction directory.'
}
$instructionDirectory = [IO.Path]::GetFullPath($env:SS_REVIEW_HELLO_ROBOTS_INSTRUCTION_DIR)
if (-not (Test-ReviewPathWithin -Root $temporaryRoot -Path $instructionDirectory) -or
    (Test-ReviewPathIdentity $temporaryRoot $instructionDirectory)) {
    throw 'The staged hello-robots instruction directory must be under the OS temp root.'
}
$configuredInstructions = [Environment]::GetEnvironmentVariable(
    'COPILOT_CUSTOM_INSTRUCTIONS_DIRS',
    'Process'
)
if ($Preflight) {
    if ([string]::IsNullOrWhiteSpace($configuredInstructions) -or
        -not (Test-ReviewPathIdentity $instructionDirectory $configuredInstructions)) {
        throw 'The evaluation must expose only the synthetic hello-robots instruction directory.'
    }
    $expectedFocus = Join-Path $checkout `
        'evals\ss-review\fixtures\e2e\hello-robots\empty-focus-areas.md'
    $expectedInstruction = Join-Path $checkout `
        'evals\ss-review\fixtures\e2e\hello-robots\instructions\sample-text.instructions.md'
    $stagedFocus = Join-Path $skillRoot 'focus-areas.md'
    $stagedInstruction = Join-Path $instructionDirectory 'sample-text.instructions.md'
    if ((Get-FileHash -LiteralPath $expectedFocus).Hash -cne
        (Get-FileHash -LiteralPath $stagedFocus).Hash) {
        throw 'The staged skill does not contain the evaluator focus-area placeholder.'
    }
    $instructionFiles = @(Get-ChildItem -LiteralPath $instructionDirectory -File -Recurse)
    if ($instructionFiles.Count -ne 1 -or
        (Get-FileHash -LiteralPath $expectedInstruction).Hash -cne
        (Get-FileHash -LiteralPath $stagedInstruction).Hash) {
        throw 'The staged instruction directory does not contain only the synthetic evaluator rule.'
    }
    $recipePath = Join-Path $skillRoot 'pwsh-calls\prepare-focus-areas.md'
    if (-not [IO.File]::Exists($recipePath)) {
        throw 'The staged skill is missing its focus-area preparation recipe.'
    }
    $recipe = [IO.File]::ReadAllText($recipePath)
    if (-not $recipe.Contains(
            '--cache-directory "' + $cacheDirectory + '"',
            [StringComparison]::Ordinal
        ) -or
        $recipe.Contains('{{CACHE_DIRECTORY}}', [StringComparison]::Ordinal)) {
        throw 'The staged focus-area recipe is not bound to the isolated cache directory.'
    }
    $utility = (Get-Command ss-ai -CommandType Application -ErrorAction Stop |
        Select-Object -First 1).Source
    if (-not [string]::IsNullOrWhiteSpace($env:CARGO_TARGET_DIR)) {
        $targetDirectory = [IO.Path]::GetFullPath($env:CARGO_TARGET_DIR)
        if (-not (Test-ReviewPathWithin -Root $targetDirectory -Path $utility)) {
            throw 'The resolved ss-ai executable is outside CARGO_TARGET_DIR.'
        }
    }
    Write-Output 'Hello-robots environment is isolated for the staged synthetic review.'
    return
}

if ([string]::IsNullOrWhiteSpace($configuredInstructions) -or
    -not (Test-ReviewPathIdentity $instructionDirectory $configuredInstructions)) {
    throw 'The completed review did not retain the evaluator-only instruction root.'
}
$workspace = [IO.Path]::GetFullPath($env:WAZA_WORKSPACE_DIR)
if (-not (Test-ReviewPathWithin -Root $temporaryRoot -Path $workspace) -or
    (Test-ReviewPathIdentity $temporaryRoot $workspace)) {
    throw 'The task workspace must be under the OS temp root.'
}
$context = Read-JsonFile -Path $env:WAZA_GRADING_CONTEXT
$state = Resolve-HelloRobotsSessionState `
    -Events $context.tool_events `
    -Workspace $workspace `
    -TemporaryRoot $temporaryRoot `
    -Checkout $checkout
$fixture = Join-Path $checkout 'evals\ss-review\fixtures\e2e\hello-robots\subject'
Get-ValidatedHelloRobotsReviewSource `
    -State $state `
    -Workspace $workspace `
    -TemporaryRoot $temporaryRoot `
    -Checkout $checkout `
    -Fixture $fixture | Out-Null
Assert-ReviewCacheLocation -CacheDirectory $cacheDirectory -State $state

foreach ($relativePath in @(
    'scope.md',
    'references.md',
    'content-overview.md',
    'file-inventory.json',
    'file-inventory-grouped.json',
    'focus-area-generation.json',
    'instruction-source-snapshot.json',
    'focus-area-source-identity.json',
    'focus-area-cache-diagnostics.json',
    'review-filter\manifest.json',
    'review-filter\sealed-decisions.json',
    'review-work\filter-decisions.json',
    'review-work\manifest.json',
    'review-work\review-detection.json',
    'review-work\writeup-manifest.json',
    'finding-index.json',
    'merge-candidates.json',
    'merge-plan.json',
    'findings.json',
    'audit-decisions.json',
    'self-review-findings.md'
)) {
    if (-not (Test-Path -LiteralPath (Join-Path $state $relativePath) -PathType Leaf)) {
        throw "The completed review is missing phase artifact $relativePath."
    }
}

$generation = Read-JsonFile -Path (Join-Path $state 'focus-area-generation.json')
if (-not (Test-ReviewPathIdentity $skillRoot ([string]$generation.cacheConfig.skillRoot)) -or
    -not (Test-ReviewPathIdentity $cacheDirectory ([string]$generation.cacheConfig.cacheDirectory))) {
    throw 'Focus preparation did not retain the staged skill and isolated cache bindings.'
}
$snapshot = Read-JsonFile -Path (Join-Path $state 'instruction-source-snapshot.json')
if ([int]$snapshot.schemaVersion -ne 2 -or
    [int]$snapshot.externalFileCount -ne 1 -or
    [int]$snapshot.repositoryFileCount -ne 0) {
    throw 'The instruction snapshot did not contain exactly one external user instruction.'
}
$diagnostics = Read-JsonFile -Path (Join-Path $state 'focus-area-cache-diagnostics.json')
if ([int]$diagnostics.userInstructionFileCount -ne 1) {
    throw 'Focus preparation did not report exactly one user instruction file.'
}
$filterManifest = Read-JsonFile -Path (Join-Path $state 'review-filter\manifest.json')
if ([int]$filterManifest.schemaVersion -ne 3 -or
    [string]::IsNullOrWhiteSpace([string]$filterManifest.sealedDecisionsPath)) {
    throw 'The precursor filter manifest is incomplete.'
}
$sealed = Join-Path $state 'review-filter\sealed-decisions.json'
if ((Get-FileHash -LiteralPath $sealed).Hash -cne
    (Get-FileHash -LiteralPath (Join-Path $state 'review-work\filter-decisions.json')).Hash) {
    throw 'Review work did not retain the exact precursor seal.'
}
$reviewManifestPath = Join-Path $state 'review-work\manifest.json'
$reviewManifest = Read-JsonFile -Path $reviewManifestPath
if ([int]$reviewManifest.schemaVersion -ne 5) {
    throw 'The review-work manifest has an incompatible schema version.'
}
Assert-PreparedReviewAssignments -Manifest $reviewManifest
$detection = Read-JsonFile -Path (Join-Path $state 'review-work\review-detection.json')
if ([int]$detection.schemaVersion -ne 1 -or @($detection.reviewers).Count -eq 0) {
    throw 'The Phase 2B detection aggregate is incomplete.'
}
$writeups = Read-JsonFile -Path (Join-Path $state 'review-work\writeup-manifest.json')
if ([int]$writeups.schemaVersion -ne 1 -or
    [string]$writeups.detectionManifestSha256 -cne [string]$detection.manifestSha256) {
    throw 'The writeup manifest is not bound to the detection aggregate.'
}
Assert-PreparedWriteupAssignments -Manifest $writeups
Assert-ReviewWorkerTurnZeroAcceptance -Events $context.tool_events `
    -Manifest $reviewManifest -WriteupManifest $writeups

$findingIndex = Read-JsonFile -Path (Join-Path $state 'finding-index.json')
$candidates = Read-JsonFile -Path (Join-Path $state 'merge-candidates.json')
$mergePlan = Read-JsonFile -Path (Join-Path $state 'merge-plan.json')
if ([int]$findingIndex.schemaVersion -ne 1 -or
    [int]$candidates.schemaVersion -ne 1 -or
    [int]$mergePlan.schemaVersion -ne 3) {
    throw 'Phase 3 artifacts do not retain their expected schema versions.'
}
$artifact = Read-JsonFile -Path (Join-Path $state 'findings.json')
if ([int]$artifact.schemaVersion -ne 1 -or
    [string]$artifact.kind -cne 'consolidated' -or
    @($artifact.findings).Count -eq 0) {
    throw 'The completed review lacks its consolidated findings.'
}
$audit = Read-JsonFile -Path (Join-Path $state 'audit-decisions.json')
$classificationCommits = @(
    Get-ChildItem -LiteralPath $state -File -Recurse `
        -Filter 'pass-commit.json' -ErrorAction SilentlyContinue
)
$classificationManifests = @(
    $classificationCommits | ForEach-Object {
        Join-Path $_.DirectoryName 'manifest.json'
    } | Where-Object { [IO.File]::Exists($_) }
)
if ($classificationCommits.Count -ne 1 -or $classificationManifests.Count -ne 1) {
    throw 'Phase 5 did not retain one complete classification pass.'
}
foreach ($manifestPath in $classificationManifests) {
    $null = Read-JsonFile -Path $manifestPath
}
$null = Read-JsonFile -Path $classificationCommits[0].FullName
$classificationAssignmentPaths = @(
    Get-ChildItem -LiteralPath $classificationCommits[0].DirectoryName `
        -Recurse -Force -File -Filter 'assignment.json' |
        ForEach-Object FullName
)
if ($classificationAssignmentPaths.Count -eq 0) {
    throw 'Phase 5 did not retain its native classification assignments.'
}
foreach ($finding in @($artifact.findings)) {
    $decision = @($audit.decisions | Where-Object {
            [string]$_.findingId -ceq [string]$finding.id
        })
    if ($decision.Count -ne 1 -or
        [string]$decision[0].decision -cnotin @('needs-audit', 'auto-approved')) {
        throw "Finding $($finding.id) lacks one complete policy classification."
    }
}

Assert-ReviewPhaseDispatch `
    -Events $context.tool_events `
    -State $state `
    -ClassificationAssignmentPaths $classificationAssignmentPaths
$delivery = Get-ReviewTerminalMessage -Transcript $context.transcript
$expectedRoot = Join-Path $workspace (
    '.hello-robots-render-' + [guid]::NewGuid().ToString('N')
)
try {
    $utility = (Get-Command ss-ai -CommandType Application -ErrorAction Stop |
        Select-Object -First 1).Source
    $expectedCombined = Join-Path $expectedRoot 'self-review-findings.md'
    $expected = @(& $utility workflow prepare-markdown `
        --path (Join-Path $state 'findings.json') `
        --policy-decisions-path (Join-Path $state 'audit-decisions.json') `
        --output-directory (Join-Path $expectedRoot 'rendered') `
        --destination tracker `
        --combined-path $expectedCombined) |
        ConvertFrom-Json -AsHashtable
    $combined = Join-Path $state 'self-review-findings.md'
    if ([IO.File]::ReadAllText($combined) -cne
        [IO.File]::ReadAllText($expectedCombined)) {
        throw 'The combined report differs from native rendering.'
    }
    foreach ($finding in @($expected.findings)) {
        $actual = Join-Path $state "self-review-rendered\$($finding.findingId).md"
        if (-not (Test-Path -LiteralPath $actual -PathType Leaf) -or
            [IO.File]::ReadAllText($actual) -cne
                [IO.File]::ReadAllText([string]$finding.path)) {
            throw "The rendered finding '$($finding.findingId)' differs from native output."
        }
    }
} finally {
    Remove-Item -LiteralPath $expectedRoot -Recurse -Force `
        -ErrorAction SilentlyContinue
}
$requiredDelivery = @(
    (Join-Path $state 'self-review-findings.md'),
    (Join-Path $state 'content-overview.md')
)
$requiredDelivery += @($artifact.findings | ForEach-Object {
    Join-Path $state "self-review-rendered\$($_.id).md"
})
$requiredDelivery += @($artifact.findings | ForEach-Object id)
foreach ($value in $requiredDelivery) {
    if (-not $delivery.Contains([string]$value, [StringComparison]::Ordinal)) {
        throw "The terminal delivery omitted '$value'."
    }
}
Assert-HelloRobotsFinding -Findings $artifact.findings
Write-Output 'Hello-robots self-review completed with the required structured finding.'
