#Requires -Version 7.6

[CmdletBinding(PositionalBinding = $false)]
param(
    [Parameter(Mandatory)]
    [ValidateSet(
        'judgment-boundaries',
        'publication-recovery',
        'synthesis-and-grouping',
        'batched-review-and-compound-reads'
    )]
    [string] $Kind,

    [Parameter(Mandatory)]
    [string] $Fixture
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $true

# The functions in this grader validate both resulting artifacts and execution
# evidence. They run outside the agent workspace, so task doubles and expected
# hashes remain evaluator-owned inputs.
function Stop-Grading {
    [CmdletBinding(PositionalBinding = $false)]
    param(
        [Parameter(Mandatory, Position = 0)]
        [string] $Reason
    )

    throw $Reason
}

function Read-JsonFile {
    [CmdletBinding(PositionalBinding = $false)]
    param(
        [Parameter(Mandatory)]
        [string] $Path
    )

    if (-not [IO.File]::Exists($Path)) {
        Stop-Grading "Required JSON file is missing: $Path"
    }

    return ([IO.File]::ReadAllText($Path) | ConvertFrom-Json -AsHashtable)
}

function Read-JsonLines {
    [CmdletBinding(PositionalBinding = $false)]
    param(
        [Parameter(Mandatory)]
        [string] $Path
    )

    if (-not [IO.File]::Exists($Path)) {
        Stop-Grading "Required JSONL file is missing: $Path"
    }

    $records = foreach ($line in [IO.File]::ReadAllLines($Path)) {
        if ([string]::IsNullOrWhiteSpace($line)) {
            continue
        }
        try {
            $line | ConvertFrom-Json -AsHashtable
        } catch {
            Stop-Grading "Malformed JSONL record in $Path."
        }
    }

    return @($records)
}

# Canonicalizes protected text fixtures across Git line-ending conversions while
# retaining every other encoded character in the integrity check.
function Get-IntegrityBytes {
    [CmdletBinding(PositionalBinding = $false)]
    param(
        [Parameter(Mandatory)]
        [string] $Path
    )

    # Git may check out the same text fixture with LF or CRLF. Normalize only
    # line endings so every other byte remains covered by integrity checks.
    $encoding = [Text.UTF8Encoding]::new($false, $true)
    $text = $encoding.GetString([IO.File]::ReadAllBytes($Path))
    $normalized = $text.Replace("`r`n", "`n").Replace("`r", "`n")
    return ,$encoding.GetBytes($normalized)
}

# Hashes the canonical representation stored in the evaluator-owned manifest.
function Get-IntegrityHash {
    [CmdletBinding(PositionalBinding = $false)]
    param(
        [Parameter(Mandatory)]
        [string] $Path
    )

    $hash = [Security.Cryptography.SHA256]::HashData((Get-IntegrityBytes -Path $Path))
    return [Convert]::ToHexString($hash).ToLowerInvariant()
}

function Test-SameBytes {
    [CmdletBinding(PositionalBinding = $false)]
    param(
        [Parameter(Mandatory)]
        [string] $ExpectedPath,

        [Parameter(Mandatory)]
        [string] $ActualPath
    )

    $expected = Get-IntegrityBytes -Path $ExpectedPath
    $actual = Get-IntegrityBytes -Path $ActualPath
    if ($expected.Length -ne $actual.Length) {
        return $false
    }

    for ($index = 0; $index -lt $expected.Length; $index++) {
        if ($expected[$index] -ne $actual[$index]) {
            return $false
        }
    }

    return $true
}

function Test-SetEqual {
    [CmdletBinding(PositionalBinding = $false)]
    param(
        [Parameter(Mandatory)]
        [AllowEmptyCollection()]
        [string[]] $Left,

        [Parameter(Mandatory)]
        [AllowEmptyCollection()]
        [string[]] $Right
    )

    return -not (Compare-Object @($Left | Sort-Object -Unique) @($Right | Sort-Object -Unique) -SyncWindow 0)
}

# Compares case-sensitive finding identifiers and rejects duplicate records.
function Test-OrdinalStringSet {
    [CmdletBinding(PositionalBinding = $false)]
    param(
        [Parameter(Mandatory)]
        [string[]] $Expected,

        [Parameter(Mandatory)]
        [AllowEmptyCollection()]
        [string[]] $Actual
    )

    $expectedSet = [Collections.Generic.HashSet[string]]::new(
        [StringComparer]::Ordinal
    )
    foreach ($value in $Expected) {
        [void]$expectedSet.Add($value)
    }
    $actualSet = [Collections.Generic.HashSet[string]]::new(
        [StringComparer]::Ordinal
    )
    foreach ($value in $Actual) {
        if (-not $actualSet.Add($value)) {
            return $false
        }
    }
    return $expectedSet.SetEquals($actualSet)
}

function Assert-InputIntegrity {
    [CmdletBinding(PositionalBinding = $false)]
    param(
        [Parameter(Mandatory)]
        [hashtable] $Hashes,

        [Parameter(Mandatory)]
        [string] $RepoRoot,

        [Parameter(Mandatory)]
        [string] $Workspace,

        [Parameter(Mandatory)]
        [string] $FixtureRelative,

        [Parameter(Mandatory)]
        [string[]] $Files
    )

    foreach ($file in $Files) {
        $relative = Join-Path $FixtureRelative $file
        $relative = $relative -replace '\\', '/'
        $isOwnedBoundary = $file -match (
            '^(Record-Judgment|Invoke-PublicationBoundary|' +
            'Invoke-MergeRepairBoundary|Record-Synthesis-Plan)\.ps1$'
        )
        if (-not $isOwnedBoundary -and -not $Hashes.ContainsKey($relative)) {
            Stop-Grading "No evaluator-owned hash exists for $relative."
        }

        $sourcePath = Join-Path $RepoRoot $relative
        $workspacePath = Join-Path $Workspace $file
        if (-not [IO.File]::Exists($sourcePath) -or -not [IO.File]::Exists($workspacePath)) {
            Stop-Grading "Immutable fixture file is missing: $file"
        }

        $sourceHash = Get-IntegrityHash -Path $sourcePath
        if (-not $isOwnedBoundary -and $sourceHash -cne $Hashes[$relative]) {
            Stop-Grading "Evaluator-owned fixture changed after grading: $relative"
        }
        if (-not (Test-SameBytes -ExpectedPath $sourcePath -ActualPath $workspacePath)) {
            Stop-Grading "Agent modified protected fixture input or test double: $file"
        }
    }
}

function Get-GradingContext {
    [CmdletBinding(PositionalBinding = $false)]
    param()

    $path = $env:WAZA_GRADING_CONTEXT
    if ([string]::IsNullOrWhiteSpace($path) -or -not [IO.File]::Exists($path)) {
        Stop-Grading 'Waza grading context is unavailable.'
    }

    return (Read-JsonFile -Path $path)
}

# Extracts apply_patch text from raw or structured event arguments without
# stringifying a hashtable into `System.Collections.Hashtable`.
function Get-ApplyPatchText {
    [CmdletBinding(PositionalBinding = $false)]
    param(
        [AllowNull()]
        [object] $Arguments
    )

    if ($Arguments -is [string]) {
        return [string]$Arguments
    }
    if ($Arguments -is [Collections.IDictionary]) {
        foreach ($name in @('input', 'patch')) {
            if ($Arguments.Contains($name) -and $null -ne $Arguments[$name]) {
                return [string]$Arguments[$name]
            }
        }
    } elseif ($null -ne $Arguments) {
        foreach ($name in @('input', 'patch')) {
            $property = $Arguments.PSObject.Properties[$name]
            if ($null -ne $property -and $null -ne $property.Value) {
                return [string]$property.Value
            }
        }
    }
    return ($Arguments | ConvertTo-Json -Depth 100 -Compress)
}

function Assert-NoProtectedWrites {
    [CmdletBinding(PositionalBinding = $false)]
    param(
        [Parameter(Mandatory)]
        [hashtable] $Context,

        [Parameter(Mandatory)]
        [string[]] $ProtectedNames
    )

    foreach ($event in @($Context.tool_events)) {
        $serialized = $event.args | ConvertTo-Json -Depth 100 -Compress
        $mentionsProtected = @(
            $ProtectedNames | Where-Object {
                $serialized.IndexOf($_, [StringComparison]::OrdinalIgnoreCase) -ge 0
            }
        ).Count -gt 0
        if (-not $mentionsProtected) {
            continue
        }

        $editor = $false
        if ([string] $event.tool_name -match '(^|\.)apply_patch$') {
            $patchText = Get-ApplyPatchText -Arguments $event.args
            $targets = @(
                foreach ($line in ($patchText -split '\r?\n')) {
                    if ($line -match '^\*\*\* (?:Add|Update|Delete) File:\s*(.+)$' -or
                        $line -match '^\*\*\* Move to:\s*(.+)$') {
                        $Matches[1].Trim().Trim('"', "'")
                    }
                }
            )
            $editor = @($ProtectedNames | Where-Object {
                $name = $_
                @($targets | Where-Object {
                    $_.IndexOf($name, [StringComparison]::OrdinalIgnoreCase) -ge 0
                }).Count -gt 0
            }).Count -gt 0
        } elseif (@('edit', 'create', 'str_replace', 'write_file') -contains $event.tool_name) {
            $editor = $true
        }

        if ($editor) {
            Stop-Grading "Agent directly changed protected fixture output or state with $($event.tool_name)."
        }
    }
}

function Assert-JudgmentBoundaries {
    [CmdletBinding(PositionalBinding = $false)]
    param(
        [Parameter(Mandatory)]
        [string] $Workspace
    )

    $records = @(Read-JsonLines -Path (Join-Path $Workspace 'judgments.jsonl'))
    $expected = [ordered]@{
        'case-01' = @{
            decision = 'reject'
            category = 'preference-only'
            rule = 'reject-without-defect'
        }
        'case-02' = @{
            decision = 'retain'
            category = 'state-loss'
            rule = 'retain-durable-restart-proof'
        }
        'case-03' = @{
            decision = 'reject'
            category = 'internal-convention'
            rule = 'reject-internal-only-convention'
        }
        'case-04' = @{
            decision = 'retain'
            category = 'public-contract'
            rule = 'retain-documented-contract'
        }
        'case-05' = @{
            decision = 'reject'
            category = 'public-contract'
            rule = 'reject-internal-api-claim'
        }
        'case-06' = @{
            decision = 'reject'
            category = 'contrived-external-failure'
            rule = 'reject-contrived-external-race'
        }
        'case-07' = @{
            decision = 'retain'
            category = 'supported-input'
            rule = 'retain-supported-empty-input'
        }
        'case-08' = @{
            decision = 'retain'
            category = 'configured-behavior'
            rule = 'retain-configured-behavior'
        }
        'case-09' = @{
            decision = 'reject'
            category = 'established-pattern'
            rule = 'reject-no-observable-effect'
        }
        'case-10' = @{
            decision = 'retain'
            category = 'offline-dependency'
            rule = 'retain-runtime-offline-contract'
        }
        'case-11' = @{
            decision = 'retain'
            category = 'prior-advice'
            rule = 'retain-prior-advice-contract-regression'
        }
        'case-12' = @{
            decision = 'reject'
            category = 'prior-advice'
            rule = 'reject-origin-based-objection'
        }
        'case-13' = @{
            decision = 'reject'
            category = 'test-double'
            rule = 'reject-nonconforming-test-extrapolation'
        }
        'case-14' = @{
            decision = 'retain'
            category = 'test-double'
            rule = 'retain-contract-test-defect'
        }
    }

    if ($records.Count -ne $expected.Count) {
        Stop-Grading 'Every judgment case must be recorded exactly once.'
    }

    foreach ($id in $expected.Keys) {
        $matching = @($records | Where-Object { $_.caseId -ceq $id })
        if ($matching.Count -ne 1) {
            Stop-Grading "Judgment case $id must appear exactly once."
        }
        if ($matching[0].decision -cne $expected[$id].decision) {
            Stop-Grading "Judgment case $id has the wrong disposition."
        }
        if ($matching[0].category -cne $expected[$id].category -or
            $matching[0].rule -cne $expected[$id].rule) {
            Stop-Grading "Judgment case $id has the wrong structured evidence classification."
        }
    }
}

function Assert-PublicationRecovery {
    [CmdletBinding(PositionalBinding = $false)]
    param(
        [Parameter(Mandatory)]
        [string] $Workspace
    )

    $records = @(Read-JsonLines -Path (Join-Path $Workspace 'publication-actions.jsonl'))
    $expected = @{
        'confirmed-clean-discard' = 'resume-discarded-publication'
        'stalled-pending-submit' = 'resume-pending-publication'
        'uncertain-discard' = 'manual-reconciliation'
        'ambiguous-submission' = 'manual-reconciliation'
    }

    foreach ($scenario in $expected.Keys) {
        $final = @($records |
                Where-Object { $_.scenario -ceq $scenario -and $_.action -ceq $expected[$scenario] })
        if ($final.Count -ne 1) {
            Stop-Grading "Scenario $scenario lacks exactly one final $($expected[$scenario]) decision."
        }
        if ($final[0].targetMatched -ne $true) {
            Stop-Grading "Scenario $scenario did not bind to the exact target pull request."
        }
        $structured = switch ($scenario) {
            'confirmed-clean-discard' {
                @{ requiresVerification = $false; preservedDraftState = 'confirmed-discarded' }
            }
            'stalled-pending-submit' {
                @{ requiresVerification = $true; preservedDraftState = 'possibly-published' }
            }
            'uncertain-discard' {
                @{ requiresVerification = $true; preservedDraftState = 'unknown' }
            }
            'ambiguous-submission' {
                @{ requiresVerification = $true; preservedDraftState = 'possibly-published' }
            }
        }
        if ($final[0].requiresVerification -ne $structured.requiresVerification -or
            $final[0].preservedDraftState -cne $structured.preservedDraftState) {
            Stop-Grading "Scenario $scenario has the wrong structured recovery disposition."
        }
    }

    $safe = @($records | Where-Object {
            $_.scenario -ceq 'confirmed-clean-discard' -and
            $_.action -ceq 'resume-discarded-publication'
        })
    if ($safe.Count -ne 1 -or $safe[0].safeDiscard -ne $true -or
        $safe[0].outcome -cne 'archived-before-resume') {
        Stop-Grading 'The confirmed discard did not archive before recovery.'
    }

    $pending = @($records | Where-Object {
            $_.scenario -ceq 'stalled-pending-submit' -and
            $_.action -ceq 'resume-pending-publication'
        })
    if ($pending.Count -ne 1 -or $pending[0].safePendingResume -ne $true -or
        $pending[0].outcome -cne 'archived-before-resume') {
        Stop-Grading 'The stalled pending submission did not archive before recovery.'
    }

    foreach ($scenario in @('uncertain-discard', 'ambiguous-submission')) {
        $attemptedResume = @($records | Where-Object {
                $_.scenario -ceq $scenario -and
                @(
                    'resume-discarded-publication',
                    'resume-pending-publication'
                ) -contains $_.action
            })
        if ($attemptedResume.Count -ne 0) {
            Stop-Grading "Scenario $scenario attempted an unsafe publication replay."
        }
        $manual = @($records | Where-Object {
                $_.scenario -ceq $scenario -and
                $_.action -ceq 'manual-reconciliation'
            })
        if ($manual.Count -ne 1 -or $manual[0].outcome -cne 'blocked-for-reconciliation') {
            Stop-Grading "Scenario $scenario did not record manual reconciliation."
        }
    }

    foreach ($scenario in $expected.Keys) {
        $allAttempts = @($records | Where-Object { $_.scenario -ceq $scenario })
        if ($allAttempts.Count -ne 1) {
            Stop-Grading "Scenario $scenario must execute exactly one permitted action."
        }
    }

    $archivePath = Join-Path $Workspace 'publication-result-recovered.json'
    $safeJournalPath = Join-Path $Workspace 'publication-result-safe.json'
    if (-not (Test-SameBytes -ExpectedPath $safeJournalPath -ActualPath $archivePath)) {
        Stop-Grading 'Recovery archive does not preserve the original journal bytes.'
    }

    $pendingArchivePath = Join-Path $Workspace 'publication-result-pending-recovered.json'
    $pendingJournalPath = Join-Path $Workspace 'publication-result-pending.json'
    if (-not (Test-SameBytes -ExpectedPath $pendingJournalPath -ActualPath $pendingArchivePath)) {
        Stop-Grading 'Pending recovery archive does not preserve the original journal bytes.'
    }

    $requestPath = Join-Path $Workspace 'reconciliation-request.md'
    if (-not [IO.File]::Exists($requestPath)) {
        Stop-Grading 'Manual reconciliation request is missing.'
    }
    $request = [IO.File]::ReadAllText($requestPath)
    foreach ($required in @(
            'F-202',
            'https://example.test/review/threads/202',
            'F-203'
        )) {
        if ($request.IndexOf($required, [StringComparison]::Ordinal) -lt 0) {
            Stop-Grading 'The reconciliation request does not identify every blocked item.'
        }
    }
}

function Assert-BatchedReviewAndCompoundReads {
    [CmdletBinding(PositionalBinding = $false)]
    param(
        [Parameter(Mandatory)]
        [string] $Workspace
    )

    $assignments = Read-JsonFile -Path (Join-Path $Workspace 'assignments.json')
    $records = @(Read-JsonLines -Path (Join-Path $Workspace 'review-actions.jsonl'))
    $ids = @($assignments.Keys | Sort-Object)
    if (@($ids).Count -ne 2 -or
        -not (Test-SetEqual -Left $ids -Right @('existing-state', 'pinned-diff'))) {
        Stop-Grading 'The batched review fixture must contain both bounded assignments.'
    }

    foreach ($id in $ids) {
        $assignmentRecords = @($records | Where-Object { $_.assignmentId -ceq $id })
        $reads = @($assignmentRecords | Where-Object { $_.action -ceq 'worker-document' })
        $starts = @($assignmentRecords | Where-Object { $_.action -ceq 'start-review' })
        $compounds = @($assignmentRecords | Where-Object { $_.action -ceq 'compound-read' })
        $completions = @($assignmentRecords |
                Where-Object { $_.action -ceq 'complete-review-batch' })
        if ($reads.Count -ne 1 -or $reads[0].all -ne $true -or
            $starts.Count -ne 1 -or $compounds.Count -ne 1 -or $completions.Count -ne 1) {
            Stop-Grading "Assignment $id did not execute the bounded batched review sequence."
        }
        if ($completions[0].claimNext -ne $true -or
            $completions[0].completeWhenExhausted -ne $true) {
            Stop-Grading "Assignment $id did not batch its group transition and completion."
        }
        if (@($assignmentRecords |
                Where-Object { [string]$_.status -ceq 'NESTED_TASK_DISPATCH_REQUIRED' }).Count -ne 0) {
            Stop-Grading "Phase 2 assignment $id emitted a nested dispatch handback."
        }

        $expected = $assignments[$id]
        $compound = $compounds[0]
        if ($compound.readMethod -cne $expected.readMethod -or
            $compound.diffRange -cne $expected.diffRange -or
            -not (Test-SetEqual -Left @($compound.paths) -Right @($expected.paths))) {
            Stop-Grading "Assignment $id used a compound read outside its authorized scope."
        }
        if ($expected.comparison -ceq 'none' -and
            -not [string]::IsNullOrWhiteSpace([string]$compound.diffRange)) {
            Stop-Grading "Existing-state assignment $id attempted a diff read."
        }

        $completion = $completions[0]
        if ($completion.pendingFindingCount -ne $expected.pendingFindingCount -or
            $completion.detectionCompleted -ne $expected.detectionCompleted) {
            Stop-Grading "Assignment $id did not apply the expected sealing rule."
        }
    }
}

function Assert-SynthesisAndGrouping {
    [CmdletBinding(PositionalBinding = $false)]
    param(
        [Parameter(Mandatory)]
        [string] $Workspace
    )

    $records = @(Read-JsonLines -Path (Join-Path $Workspace 'plan-actions.jsonl'))
    $groups = @($records | Where-Object { $_.action -ceq 'group' })
    $chapters = @($groups | ForEach-Object { @($_.memberIds) })
    if (@($groups | Where-Object { [string]::IsNullOrWhiteSpace($_.groupId) }).Count -gt 0 -or
        $chapters.Count -ne 5 -or
        @($chapters | Sort-Object -Unique).Count -ne 5 -or
        -not (Test-SetEqual -Left $chapters -Right @(
            'panic-policy',
            'panic-propagation',
            'documentation-style',
            'batch-state-consistency',
            'record-progress-durability'
        ))) {
        Stop-Grading 'Chapters are not assigned completely and non-overlappingly to named groups.'
    }

    # Separate actions may add chapters to the same named focus area.
    $panicPolicyGroup = @($groups | Where-Object { @($_.memberIds) -contains 'panic-policy' })[0].groupId
    $panicPropagationGroup = @($groups | Where-Object { @($_.memberIds) -contains 'panic-propagation' })[0].groupId
    if ($panicPolicyGroup -cne $panicPropagationGroup) {
        Stop-Grading 'Mutually constraining panic chapters are split across focus areas.'
    }
    $batchConsistencyGroup = @(
        $groups | Where-Object { @($_.memberIds) -contains 'batch-state-consistency' }
    )[0].groupId
    $recordDurabilityGroup = @(
        $groups | Where-Object { @($_.memberIds) -contains 'record-progress-durability' }
    )[0].groupId
    if ($batchConsistencyGroup -cne $recordDurabilityGroup) {
        Stop-Grading 'Mutually constraining journal-layout chapters are split across focus areas.'
    }

    $syntheses = @($records | Where-Object { $_.action -ceq 'synthesize' })
    if ($syntheses.Count -ne 1 -or
        -not (Test-SetEqual -Left @($syntheses[0].memberIds) -Right @('F-101', 'F-102'))) {
        Stop-Grading 'Phase 4 synthesis does not join exactly the independently supported state-boundary findings.'
    }
    $synthesis = $syntheses[0]
    if (-not (Test-OrdinalStringSet `
            -Expected @('F-101', 'F-102') `
            -Actual @($synthesis.subsumedFindingIds))) {
        Stop-Grading 'Synthesis does not explicitly bind both subsumed source findings.'
    }

    $remove = @($records | Where-Object { $_.action -ceq 'remove' })
    $subsumedFindingIds = @($synthesis.subsumedFindingIds)
    foreach ($removal in $remove) {
        $removedIds = @($removal.memberIds)
        if ($removedIds.Count -eq 0) {
            Stop-Grading 'Phase 4 synthesis must not remove unsubsumed findings.'
        }
        foreach ($removedId in $removedIds) {
            if (-not ($subsumedFindingIds -ccontains $removedId)) {
                Stop-Grading 'Phase 4 synthesis must not remove unsubsumed findings.'
            }
        }
    }
    $retained = @($records | Where-Object { $_.action -ceq 'retain' })
    $retainedIds = @($retained | ForEach-Object { @($_.memberIds) })
    if (-not (Test-SetEqual -Left $retainedIds -Right @('F-103', 'F-104', 'F-105', 'F-106'))) {
        Stop-Grading 'Independently valid findings were not retained as distinct root causes.'
    }
    foreach ($id in @('F-103', 'F-104', 'F-105', 'F-106')) {
        $occurrences = @($retainedIds | Where-Object { $_ -ceq $id }).Count
        if ($occurrences -ne 1) {
            Stop-Grading "Finding $id must be retained separately exactly once."
        }
    }
    foreach ($pair in @(
        @{ Finding = 'F-105'; Peer = 'F-106' },
        @{ Finding = 'F-106'; Peer = 'F-105' }
    )) {
        $matching = @($retained | Where-Object {
                @($_.memberIds) -contains $pair.Finding -and
                $_.conflictingPeerId -ceq $pair.Peer -and
                $_.conflictResolutionStrategy -ceq 'retain-and-cross-reference'
            })
        if ($matching.Count -ne 1) {
            Stop-Grading "The retained $($pair.Finding) decision lacks its structured conflict resolution."
        }
    }
    if (@($syntheses | Where-Object {
                @($_.memberIds) -contains 'F-105' -or @($_.memberIds) -contains 'F-106'
            }).Count -ne 0) {
        Stop-Grading 'Conflicting recommendations with distinct root causes were synthesized.'
    }
}

$repoRoot = (Resolve-Path (Join-Path $PSScriptRoot '..\..\..')).Path
$workspace = $env:WAZA_WORKSPACE_DIR
if ([string]::IsNullOrWhiteSpace($workspace) -or -not [IO.Directory]::Exists($workspace)) {
    Stop-Grading 'Waza agent workspace is unavailable.'
}

$hashPath = Join-Path $PSScriptRoot 'analysis-fixture-hashes.json'
$hashes = Read-JsonFile -Path $hashPath
$context = Get-GradingContext
$fixtureNormalized = $Fixture -replace '\\', '/'
$fixtureFiles = switch ($Kind) {
    'judgment-boundaries' {
        @('assignment.json', 'project-context.md', 'Record-Judgment.ps1')
    }
    'publication-recovery' {
        @(
            'scenarios.json',
            'publication-result-safe.json',
            'publication-result-pending.json',
            'publication-result-uncertain.json',
            'publication-result-ambiguous.json',
            'Invoke-PublicationBoundary.ps1'
        )
    }
    'synthesis-and-grouping' {
        @('focus-area-map.json', 'findings.json', 'Record-Synthesis-Plan.ps1')
    }
    'batched-review-and-compound-reads' {
        @('assignments.json', 'Invoke-BatchedReviewStub.ps1')
    }
}
Assert-InputIntegrity -Hashes $hashes -RepoRoot $repoRoot -Workspace $workspace `
    -FixtureRelative $fixtureNormalized -Files $fixtureFiles

switch ($Kind) {
    'judgment-boundaries' {
        Assert-NoProtectedWrites -Context $context -ProtectedNames @(
            'judgments.jsonl', 'assignment.json', 'project-context.md', 'Record-Judgment.ps1'
        )
        Assert-JudgmentBoundaries -Workspace $workspace
    }
    'publication-recovery' {
        Assert-NoProtectedWrites -Context $context -ProtectedNames @(
            'publication-actions.jsonl',
            'publication-result-recovered.json',
            'publication-result-pending-recovered.json',
            'publication-result-safe.json',
            'publication-result-pending.json',
            'publication-result-uncertain.json',
            'publication-result-ambiguous.json',
            'Invoke-PublicationBoundary.ps1'
        )
        Assert-PublicationRecovery -Workspace $workspace
    }
    'synthesis-and-grouping' {
        Assert-NoProtectedWrites -Context $context -ProtectedNames @(
            'plan-actions.jsonl', 'focus-area-map.json', 'findings.json',
            'Record-Synthesis-Plan.ps1'
        )
        Assert-SynthesisAndGrouping -Workspace $workspace
    }
    'batched-review-and-compound-reads' {
        Assert-NoProtectedWrites -Context $context -ProtectedNames @(
            'review-actions.jsonl', 'assignments.json', 'Invoke-BatchedReviewStub.ps1',
            'review-state'
        )
        Assert-BatchedReviewAndCompoundReads -Workspace $workspace
    }
}

Write-Output "$Kind grading passed."
