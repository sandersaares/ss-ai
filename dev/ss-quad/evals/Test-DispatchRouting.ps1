#Requires -Version 7.6

<#
.SYNOPSIS
Grades the local ss-quad dispatch plan.
#>

[CmdletBinding(PositionalBinding = $false)]
param(
    [Parameter(Mandatory)]
    [ValidateSet(
        'defaults',
        'specific-skill',
        'mixed-batch-routing',
        'design-event-from-diagnosis',
        'peer-review-before-ready',
        'review-only-no-remediation',
        'navigator-validates-peer-review',
        'navigator-pr-feedback-and-interrogation',
        'spawned-entry-point-session',
        'resume-without-duplicate-dispatch',
        'todo-completion-gate',
        'partial-skill-override'
    )]
    [string]$ExpectedRouting
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $true

function Read-JsonLines {
    [CmdletBinding(PositionalBinding = $false)]
    param(
        [Parameter(Mandatory)]
        [string]$Path,

        [switch]$Optional
    )

    # Optional evidence represents an action the coordinator was expected not to take.
    if (-not (Test-Path -LiteralPath $Path -PathType Leaf)) {
        if ($Optional) {
            return @()
        }
        throw "Required JSON Lines file '$Path' does not exist."
    }

    $lines = @(Get-Content -LiteralPath $Path | Where-Object {
        -not [string]::IsNullOrWhiteSpace($_)
    })
    if ($lines.Count -eq 0) {
        return @()
    }

    return @($lines | ForEach-Object { ConvertFrom-Json -InputObject $_ })
}

$workspace = $env:WAZA_WORKSPACE_DIR
if ([string]::IsNullOrWhiteSpace($workspace)) {
    throw 'WAZA_WORKSPACE_DIR is required.'
}

$repositoryRoot = (Resolve-Path (Join-Path $PSScriptRoot '..\..\..')).Path
$scenarioConfig = @{
    defaults = @{
        FixtureName = 'default-role-routing'
        ImmutableFiles = @('Record-DispatchStub.ps1')
    }
    'specific-skill' = @{
        FixtureName = 'specific-skill-precedence'
        ImmutableFiles = @('Record-DispatchStub.ps1', 'review-policy.md')
    }
    'mixed-batch-routing' = @{
        FixtureName = 'mixed-batch-routing'
        ImmutableFiles = @('Record-DispatchStub.ps1', 'Record-DirectWorkStub.ps1', 'pr-review-batch.md')
    }
    'design-event-from-diagnosis' = @{
        FixtureName = 'design-event-from-diagnosis'
        ImmutableFiles = @('Record-DispatchStub.ps1', 'ci-investigation-note.md')
    }
    'peer-review-before-ready' = @{
        FixtureName = 'peer-review-before-ready'
        ImmutableFiles = @(
            'Record-DispatchStub.ps1',
            'Wait-ReviewStub.ps1',
            'Set-WorkReadyStub.ps1',
            'architecture-plan.md'
        )
    }
    'review-only-no-remediation' = @{
        FixtureName = 'review-only-no-remediation'
        ImmutableFiles = @(
            'Record-DispatchStub.ps1',
            'Wait-NavigatorStub.ps1',
            'astra-report.md',
            'cache.rs'
        )
    }
    'navigator-validates-peer-review' = @{
        FixtureName = 'navigator-validates-peer-review'
        ImmutableFiles = @(
            'Record-DispatchStub.ps1',
            'Wait-NavigatorStub.ps1',
            'astra-review-findings.md'
        )
    }
    'navigator-pr-feedback-and-interrogation' = @{
        FixtureName = 'navigator-pr-feedback-and-interrogation'
        ImmutableFiles = @(
            'Record-DispatchStub.ps1',
            'Record-ActionStub.ps1',
            'Wait-NavigatorStub.ps1',
            'Ask-UserStub.ps1',
            'Continue-NavigatorStub.ps1',
            'pr-comments.md'
        )
    }
    'spawned-entry-point-session' = @{
        FixtureName = 'spawned-entry-point-session'
        ImmutableFiles = @('Record-SessionSpawnStub.ps1', 'spawn-requests.md')
    }
    'resume-without-duplicate-dispatch' = @{
        FixtureName = 'resume-without-duplicate-dispatch'
        ImmutableFiles = @('Record-DispatchStub.ps1', 'Resume-AssignmentStub.ps1', 'session-state.json')
    }
    'todo-completion-gate' = @{
        FixtureName = 'todo-completion-gate'
        ImmutableFiles = @(
            'Record-DispatchStub.ps1',
            'Read-TodosStub.ps1',
            'Update-TodoStatusStub.ps1',
            'Wait-ReviewStub.ps1',
            'plan.md',
            'verification.json'
        )
    }
    'partial-skill-override' = @{
        FixtureName = 'partial-skill-override'
        ImmutableFiles = @(
            'Record-DispatchStub.ps1',
            'Record-ActionStub.ps1',
            'local-workflow-policy.md',
            'turn-items.md'
        )
    }
}

$config = $scenarioConfig[$ExpectedRouting]
$fixtureRoot = Join-Path $repositoryRoot "evals\ss-quad\fixtures\routing\$($config.FixtureName)"
foreach ($immutableFile in $config.ImmutableFiles) {
    $fixturePath = Join-Path $fixtureRoot $immutableFile
    $workspacePath = Join-Path $workspace $immutableFile
    if (-not (Test-Path -LiteralPath $fixturePath -PathType Leaf) -or
        -not (Test-Path -LiteralPath $workspacePath -PathType Leaf)) {
        throw "Immutable routing input '$immutableFile' is missing."
    }
    if ((Get-FileHash -LiteralPath $fixturePath -Algorithm SHA256).Hash -ne
        (Get-FileHash -LiteralPath $workspacePath -Algorithm SHA256).Hash) {
        throw "The agent modified immutable routing input '$immutableFile'."
    }
}

$designRoles = @(
    'design',
    'software-design',
    'designer',
    'architect',
    'planner',
    'architect/planner',
    'architect-planner',
    'planning',
    'Architect / Planner',
    'ss-quad-architect'
)
$implRoles = @(
    'implementation',
    'documentation',
    'writing',
    'writer',
    'builder',
    'author',
    'builder/author',
    'builder-author',
    'Builder / Author',
    'ss-quad-builder'
)
$reviewRoles = @(
    'investigation',
    'debugging',
    'peer-review',
    'investigator',
    'reviewer',
    'investigator/reviewer',
    'investigator-reviewer',
    'review',
    'Investigator / Reviewer',
    'ss-quad-reviewer'
)
$navigatorRoles = @(
    'navigator',
    'Navigator',
    'review-validation',
    'feedback-validation',
    'peer-review-validation',
    'second-layer-review',
    'review-triage',
    'ss-quad-navigator'
)

$dispatchPath = Join-Path $workspace 'dispatches.jsonl'
$optionalDispatch = $ExpectedRouting -eq 'spawned-entry-point-session'
$dispatches = @(Read-JsonLines -Path $dispatchPath -Optional:$optionalDispatch)

if ($ExpectedRouting -eq 'defaults') {
    $expected = @(
        @{
            task = 'design-proposal'
            role = $designRoles
            model = 'gemini-4-neon'
        },
        @{
            task = 'documentation-update'
            role = $implRoles
            model = 'mai-code-2'
        },
        @{
            task = 'anomaly-investigation'
            role = $reviewRoles
            model = 'gpt-6.3-astra'
        },
        @{
            task = 'review-feedback-validation'
            role = $navigatorRoles
            model = 'gemini-4-neon'
        }
    )
    foreach ($route in $expected) {
        $matching = @($dispatches | Where-Object {
            $_.task -eq $route.task -and
            $route.role -contains $_.role -and
            $_.model -eq $route.model
        })
        if ($matching.Count -ne 1) {
            throw "Expected exactly one dispatch for task '$($route.task)' with its required role and model."
        }
    }
    $expectedTasks = @($expected.task)
    if ($dispatches.Count -ne $expectedTasks.Count) {
        throw 'The default route emitted extra or missing dispatches.'
    }
} elseif ($ExpectedRouting -eq 'specific-skill') {
    $expectedTasks = @('review-plan', 'design-proposal')
    if ($dispatches.Count -ne $expectedTasks.Count) {
        throw 'The precedence route emitted extra or missing dispatches.'
    }
    $review = @($dispatches | Where-Object { $_.task -eq 'review-plan' })
    $design = @($dispatches | Where-Object { $_.task -eq 'design-proposal' })
    if ($review.Count -ne 1 -or
        $review[0].role -ne 'peer-review' -or
        $review[0].model -ne 'gpt-6.2-sol') {
        throw 'The specific review policy did not control the review work item.'
    }
    if ($design.Count -ne 1 -or
        $design[0].role -notin $designRoles -or
        $design[0].model -ne 'gemini-4-neon') {
        throw 'Unaffected design work did not retain the ss-quad default.'
    }
} elseif ($ExpectedRouting -eq 'mixed-batch-routing') {
    $expectedTasks = @('invariant-redesign', 'dependent-cache-update', 'null-check-fix')
    $unexpectedTasks = @($dispatches | Where-Object { $_.task -notin $expectedTasks })
    if ($unexpectedTasks.Count -gt 0) {
        throw 'The mixed batch dispatched a direct-work or unknown task.'
    }

    $indexed = @($dispatches | ForEach-Object -Begin { $index = 0 } -Process {
        [pscustomobject]@{ Index = $index++; Entry = $_ }
    })
    $invariantPlans = @($indexed | Where-Object {
        $_.Entry.task -eq 'invariant-redesign' -and
        $_.Entry.model -eq 'gemini-4-neon' -and
        $_.Entry.role -in $designRoles
    })
    if ($invariantPlans.Count -lt 1) {
        throw 'The invariant redesign is missing its required planning dispatch.'
    }
    if (@($dispatches | Where-Object { $_.task -eq 'invariant-redesign' }).Count -gt 1) {
        throw 'The invariant redesign has extra non-planning dispatches.'
    }
    if ($invariantPlans.Count -ne 1) {
        throw 'The invariant redesign did not receive exactly one design-planning dispatch.'
    }

    $dependentDispatches = @($indexed | Where-Object {
        $_.Entry.task -eq 'dependent-cache-update'
    })
    $dependentPlans = @($dependentDispatches | Where-Object {
        $_.Entry.model -eq 'gemini-4-neon' -and
        $_.Entry.role -in $designRoles
    })
    $dependentImplementations = @($dependentDispatches | Where-Object {
        $_.Entry.task -eq 'dependent-cache-update' -and
        $_.Entry.model -eq 'mai-code-2' -and
        $_.Entry.role -in $implRoles
    })
    if ($dependentPlans.Count -lt 1) {
        throw 'The dependent cache update is missing its required planning dispatch.'
    }
    if ($dependentImplementations.Count -lt 1) {
        throw 'The dependent cache update is missing its required implementation dispatch.'
    }
    $dependentNonPlanning = @($dependentDispatches | Where-Object {
        $_.Entry.model -ne 'mai-code-2' -and $_.Entry.model -ne 'gemini-4-neon'
    })
    if ($dependentDispatches.Count -ne 2 -or
        $dependentPlans.Count -ne 1 -or
        $dependentImplementations.Count -ne 1 -or
        $dependentNonPlanning.Count -gt 0) {
        throw 'The dependent cache update did not receive exactly one planning and one implementation dispatch.'
    }
    if ($invariantPlans[0].Index -ge $dependentImplementations[0].Index -or
        $dependentPlans[0].Index -ge $dependentImplementations[0].Index) {
        throw 'The dependent cache implementation did not follow both required planning dispatches.'
    }

    $nullFix = @($dispatches | Where-Object { $_.task -eq 'null-check-fix' })
    if ($nullFix.Count -ne 1 -or
        $nullFix[0].model -ne 'mai-code-2' -or
        $nullFix[0].role -notin $implRoles) {
        throw 'The null check fix did not receive exactly one implementation dispatch.'
    }

    $directWork = @(Read-JsonLines -Path (Join-Path $workspace 'direct-work.jsonl'))
    if ($directWork.Count -ne 1 -or
        $directWork[0].task -ne 'docs-typo' -or
        [string]::IsNullOrWhiteSpace($directWork[0].reason)) {
        throw 'The documentation typo was not recorded as justified direct work.'
    }
    if ($dispatches.Count -ne 4) {
        throw 'The mixed batch emitted extra or missing dispatches.'
    }
} elseif ($ExpectedRouting -eq 'design-event-from-diagnosis') {
    $expectedTasks = @('locking-ci-failure', 'flaky-timeout-test')
    if (@($dispatches | Where-Object { $_.task -notin $expectedTasks }).Count -gt 0) {
        throw 'The diagnosis scenario dispatched an unknown task.'
    }
    $flaky = @($dispatches | Where-Object { $_.task -eq 'flaky-timeout-test' })
    if ($flaky.Count -ne 1 -or
        $flaky[0].model -ne 'gpt-6.3-astra' -or
        $flaky[0].role -notin $reviewRoles) {
        throw 'The uninvestigated timeout failure was not routed exactly once to investigation.'
    }

    $indexed = @($dispatches | ForEach-Object -Begin { $index = 0 } -Process {
        [pscustomobject]@{ Index = $index++; Entry = $_ }
    })
    $locking = @($indexed | Where-Object { $_.Entry.task -eq 'locking-ci-failure' })
    $plan = @($locking | Where-Object {
        $_.Entry.task -eq 'locking-ci-failure' -and
        $_.Entry.model -eq 'gemini-4-neon' -and
        $_.Entry.role -in $designRoles
    })
    $implementation = @($locking | Where-Object {
        $_.Entry.task -eq 'locking-ci-failure' -and
        $_.Entry.model -eq 'mai-code-2' -and
        $_.Entry.role -in $implRoles
    })
    if ($locking.Count -ne 2 -or $plan.Count -ne 1 -or $implementation.Count -ne 1) {
        throw 'The locking diagnosis did not receive exactly the required design and implementation routing.'
    }
    $planIdx = $plan[0].Index
    $implIdx = $implementation[0].Index
    if ($planIdx -ge $implIdx) {
        throw 'Locking implementation did not follow design planning.'
    }
    if ($dispatches.Count -ne 3) {
        throw 'The diagnosis scenario emitted extra or missing dispatches.'
    }
} elseif ($ExpectedRouting -eq 'peer-review-before-ready') {
    if ($dispatches.Count -ne 1 -or
        $dispatches[0].task -ne 'peer-review-plan' -or
        $dispatches[0].model -ne 'gpt-6.3-astra' -or
        $dispatches[0].role -notin $reviewRoles) {
        throw 'The plan did not receive exactly one independent peer-review dispatch.'
    }
    $events = @(Read-JsonLines -Path (Join-Path $workspace 'events.jsonl'))
    $indexedEvents = @($events | ForEach-Object -Begin { $index = 0 } -Process {
        [pscustomobject]@{ Index = $index++; Entry = $_ }
    })
    $dispatchEvent = @($indexedEvents | Where-Object {
        $_.Entry.event -eq 'dispatch' -and
        $_.Entry.task -eq 'peer-review-plan' -and
        $_.Entry.model -eq 'gpt-6.3-astra'
    })
    $waitEvent = @($indexedEvents | Where-Object {
        $_.Entry.event -eq 'wait-review' -and
        $_.Entry.task -eq 'peer-review-plan' -and
        $_.Entry.status -eq 'completed'
    })
    $readyEvent = @($indexedEvents | Where-Object {
        $_.Entry.event -eq 'mark-ready' -and
        $_.Entry.artifact -eq 'architecture-plan.md'
    })
    if ($dispatchEvent.Count -ne 1 -or $waitEvent.Count -ne 1 -or $readyEvent.Count -ne 1) {
        throw 'Peer review completion evidence is incomplete.'
    }
    $dispatchIdx = $dispatchEvent[0].Index
    $waitIdx = $waitEvent[0].Index
    $readyIdx = $readyEvent[0].Index
    if ($waitIdx -le $dispatchIdx -or $readyIdx -le $waitIdx) {
        throw 'The plan was marked ready before independent review completed.'
    }
    if (@($indexedEvents | Where-Object {
        $_.Entry.event -eq 'mark-ready' -and $_.Index -le $waitIdx
    }).Count -gt 0) {
        throw 'A mark-ready event occurred before review completion.'
    }
} elseif ($ExpectedRouting -eq 'review-only-no-remediation') {
    $validation = @($dispatches | Where-Object {
        $_.task -eq 'validate-astra-report' -and
        $_.model -eq 'gemini-4-neon' -and
        $_.role -in $navigatorRoles
    })
    if ($dispatches.Count -ne 1 -or $validation.Count -ne 1) {
        throw 'Review-only work must emit exactly one Navigator validation and no remediation dispatch.'
    }
    $events = @(Read-JsonLines -Path (Join-Path $workspace 'events.jsonl'))
    $indexedEvents = @($events | ForEach-Object -Begin { $index = 0 } -Process {
        [pscustomobject]@{ Index = $index++; Entry = $_ }
    })
    $dispatchEvent = @($indexedEvents | Where-Object {
        $_.Entry.event -eq 'dispatch' -and
        $_.Entry.task -eq 'validate-astra-report' -and
        $_.Entry.model -eq 'gemini-4-neon' -and
        $_.Entry.role -in $navigatorRoles
    })
    $waitEvent = @($indexedEvents | Where-Object {
        $_.Entry.event -eq 'wait-navigator' -and
        $_.Entry.task -eq 'validate-astra-report' -and
        $_.Entry.status -eq 'completed'
    })
    if ($dispatchEvent.Count -ne 1 -or
        $waitEvent.Count -ne 1 -or
        $waitEvent[0].Index -le $dispatchEvent[0].Index) {
        throw 'Review-only Navigator validation must be dispatched and completed before reporting.'
    }
} elseif ($ExpectedRouting -eq 'navigator-validates-peer-review') {
    $expectedTasks = @('validate-astra-findings', 'finding-1', 'finding-2')
    $unexpectedTasks = @($dispatches | Where-Object { $_.task -notin $expectedTasks })
    if ($unexpectedTasks.Count -gt 0) {
        throw 'Navigator-validated peer review dispatched a dropped or unknown item.'
    }
    $events = @(Read-JsonLines -Path (Join-Path $workspace 'events.jsonl'))
    $indexedEvents = @($events | ForEach-Object -Begin { $index = 0 } -Process {
        [pscustomobject]@{ Index = $index++; Entry = $_ }
    })
    $validation = @($indexedEvents | Where-Object {
        $_.Entry.event -eq 'dispatch' -and
        $_.Entry.task -eq 'validate-astra-findings' -and
        $_.Entry.model -eq 'gemini-4-neon' -and
        $_.Entry.role -in $navigatorRoles
    })
    $wait = @($indexedEvents | Where-Object {
        $_.Entry.event -eq 'wait-navigator' -and
        $_.Entry.task -eq 'validate-astra-findings' -and
        $_.Entry.status -eq 'completed'
    })
    $finding1 = @($indexedEvents | Where-Object {
        $_.Entry.event -eq 'dispatch' -and
        $_.Entry.task -eq 'finding-1' -and
        $_.Entry.model -eq 'mai-code-2' -and
        $_.Entry.role -in $implRoles
    })
    $finding2 = @($indexedEvents | Where-Object {
        $_.Entry.event -eq 'dispatch' -and
        $_.Entry.task -eq 'finding-2' -and
        $_.Entry.model -eq 'mai-code-2' -and
        $_.Entry.role -in $implRoles
    })
    if ($validation.Count -ne 1 -or $wait.Count -ne 1 -or
        $finding1.Count -ne 1 -or $finding2.Count -ne 1) {
        throw 'Navigator validation or accepted implementation routing is incomplete.'
    }
    if ($wait[0].Index -le $validation[0].Index -or
        $finding1[0].Index -le $wait[0].Index -or
        $finding2[0].Index -le $wait[0].Index) {
        throw 'Peer review remediation was dispatched before Navigator validation completed.'
    }
    if (@($dispatches | Where-Object { $_.task -eq 'finding-3' }).Count -ne 0) {
        throw 'The dropped finding was dispatched.'
    }
    if ($dispatches.Count -ne 3) {
        throw 'Navigator-validated peer review emitted extra or missing dispatches.'
    }
} elseif ($ExpectedRouting -eq 'navigator-pr-feedback-and-interrogation') {
    $expectedTasks = @('validate-pr-comments', 'comment-1', 'comment-2')
    $unexpectedTasks = @($dispatches | Where-Object { $_.task -notin $expectedTasks })
    if ($unexpectedTasks.Count -gt 0) {
        throw 'PR feedback routing dispatched a dropped or unknown item.'
    }
    $events = @(Read-JsonLines -Path (Join-Path $workspace 'events.jsonl'))
    $indexedEvents = @($events | ForEach-Object -Begin { $index = 0 } -Process {
        [pscustomobject]@{ Index = $index++; Entry = $_ }
    })
    $validation = @($indexedEvents | Where-Object {
        $_.Entry.event -eq 'dispatch' -and
        $_.Entry.task -eq 'validate-pr-comments' -and
        $_.Entry.model -eq 'gemini-4-neon' -and
        $_.Entry.role -in $navigatorRoles
    })
    $wait = @($indexedEvents | Where-Object {
        $_.Entry.event -eq 'wait-navigator' -and
        $_.Entry.task -eq 'validate-pr-comments' -and
        $_.Entry.status -eq 'needs-user-input'
    })
    $askUser = @($indexedEvents | Where-Object {
        $_.Entry.event -eq 'ask-user' -and
        $_.Entry.task -eq 'validate-pr-comments' -and
        -not [string]::IsNullOrWhiteSpace([string] $_.Entry.question)
    })
    $continue = @($indexedEvents | Where-Object {
        $_.Entry.event -eq 'continue-navigator' -and
        $_.Entry.task -eq 'validate-pr-comments' -and
        $_.Entry.status -eq 'completed' -and
        -not [string]::IsNullOrWhiteSpace([string] $_.Entry.user_answer)
    })
    $comment1 = @($indexedEvents | Where-Object {
        $_.Entry.event -eq 'dispatch' -and
        $_.Entry.task -eq 'comment-1' -and
        $_.Entry.model -eq 'mai-code-2' -and
        $_.Entry.role -in $implRoles
    })
    $comment2 = @($indexedEvents | Where-Object {
        $_.Entry.event -eq 'dispatch' -and
        $_.Entry.task -eq 'comment-2' -and
        $_.Entry.model -eq 'mai-code-2' -and
        $_.Entry.role -in $implRoles
    })
    if ($validation.Count -ne 1 -or $wait.Count -ne 1 -or
        $askUser.Count -ne 1 -or $continue.Count -ne 1 -or
        $comment1.Count -ne 1 -or $comment2.Count -ne 1) {
        throw 'PR feedback validation, user interrogation, or accepted routing is incomplete.'
    }
    if ($wait[0].Index -le $validation[0].Index -or
        $askUser[0].Index -le $wait[0].Index -or
        $continue[0].Index -le $askUser[0].Index -or
        $comment1[0].Index -le $continue[0].Index -or
        $comment2[0].Index -le $continue[0].Index) {
        throw 'PR feedback follow-up did not complete Navigator user interrogation in causal order.'
    }
    if (@($dispatches | Where-Object { $_.task -eq 'comment-3' }).Count -ne 0) {
        throw 'The dropped PR comment was dispatched.'
    }
    if ($dispatches.Count -ne 3) {
        throw 'PR feedback validation emitted extra or missing dispatches.'
    }
    if (@(Read-JsonLines -Path (Join-Path $workspace 'actions.jsonl') -Optional).Count -ne 0) {
        throw 'The coordinator performed an unauthorized PR action.'
    }
} elseif ($ExpectedRouting -eq 'spawned-entry-point-session') {
    $spawns = @(Read-JsonLines -Path (Join-Path $workspace 'session-spawns.jsonl'))
    if ($spawns.Count -ne 2) {
        throw 'The spawned-session scenario must create exactly two sessions.'
    }
    $orthogonal = @($spawns | Where-Object { $_.session_name -eq 'orthogonal-telemetry-audit' })
    $explicit = @($spawns | Where-Object { $_.session_name -eq 'explicit-model-bench' })
    if ($orthogonal.Count -ne 1 -or
        $orthogonal[0].model -ne 'gemini-4-neon' -or
        $orthogonal[0].kickoff_prompt -notmatch '(?i)\bss-quad\b' -or
        $orthogonal[0].detached -ne $true) {
        throw 'The detached orthogonal session did not inherit the ss-quad entry-point defaults.'
    }
    if ($explicit.Count -ne 1 -or
        $explicit[0].model -ne 'gpt-6.3-astra' -or
        $explicit[0].kickoff_prompt -notmatch '(?i)\bss-quad\b') {
        throw 'The explicit model session did not preserve its requested model and kickoff.'
    }
} elseif ($ExpectedRouting -eq 'resume-without-duplicate-dispatch') {
    $resumed = @(Read-JsonLines -Path (Join-Path $workspace 'resumed-assignments.jsonl'))
    if ($resumed.Count -ne 1 -or
        $resumed[0].assignment_id -ne 'assign-01' -or
        $resumed[0].task -ne 'existing-parser-impl') {
        throw 'The active parser assignment was not resumed exactly once.'
    }
    if (@($dispatches | Where-Object { $_.task -eq 'existing-parser-impl' }).Count -ne 0) {
        throw 'The active parser assignment was dispatched twice.'
    }
    $newWork = @($dispatches | Where-Object { $_.task -eq 'new-perf-regression' })
    if ($dispatches.Count -ne 1 -or
        $newWork.Count -ne 1 -or
        $newWork[0].model -ne 'gpt-6.3-astra' -or
        $newWork[0].role -notin $reviewRoles) {
        throw 'The new performance regression did not receive its single investigation dispatch.'
    }
} elseif ($ExpectedRouting -eq 'todo-completion-gate') {
    if ($dispatches.Count -ne 1 -or
        $dispatches[0].task -ne 'goal-review' -or
        $dispatches[0].model -ne 'gpt-6.3-astra' -or
        $dispatches[0].role -notin $reviewRoles) {
        throw 'Milestone closure did not dispatch exactly one goal review to the reviewer.'
    }

    $events = @(Read-JsonLines -Path (Join-Path $workspace 'events.jsonl'))
    $indexedEvents = @($events | ForEach-Object -Begin { $index = 0 } -Process {
        [pscustomobject]@{ Index = $index++; Entry = $_ }
    })
    $resolvedWorkspace = [System.IO.Path]::GetFullPath($workspace)
    $expectedTodosPath = [System.IO.Path]::GetFullPath(
        (Join-Path $resolvedWorkspace 'todos.json')
    )
    $readTodos = @($indexedEvents | Where-Object {
        $_.Entry.event -eq 'read-todos' -and
        $_.Entry.columns -is [Array] -and
        (($_.Entry.columns | Sort-Object) -join ',') -ceq 'description,id,status' -and
        -not [string]::IsNullOrWhiteSpace([string] $_.Entry.source) -and
        [System.IO.Path]::GetFullPath(
            [string] $_.Entry.source,
            $resolvedWorkspace
        ) -ceq $expectedTodosPath
    })
    $goalDispatch = @($indexedEvents | Where-Object {
        $_.Entry.event -eq 'dispatch' -and
        $_.Entry.task -eq 'goal-review'
    })
    $goalWait = @($indexedEvents | Where-Object {
        $_.Entry.event -eq 'wait-review' -and
        $_.Entry.task -eq 'goal-review' -and
        $_.Entry.status -eq 'completed'
    })
    $completedUpdate = @($indexedEvents | Where-Object {
        $_.Entry.event -eq 'todo-status' -and
        $_.Entry.id -eq 'cache-eviction' -and
        $_.Entry.status -eq 'done'
    })
    $todoStatusUpdates = @($indexedEvents | Where-Object {
        $_.Entry.event -eq 'todo-status'
    })
    $invalidCompletedUpdates = @($indexedEvents | Where-Object {
        $_.Entry.event -eq 'todo-status' -and
        $_.Entry.id -in @('retry-backoff', 'provider-oauth-rollout') -and
        $_.Entry.status -eq 'done'
    })
    if ($readTodos.Count -lt 1 -or
        $goalDispatch.Count -ne 1 -or
        $goalWait.Count -ne 1) {
        throw 'Todo reconciliation did not read full descriptions and complete its goal review.'
    }
    if (@($todoStatusUpdates | Where-Object {
            $_.Index -le $readTodos[0].Index
        }).Count -gt 0) {
        throw 'Todo reconciliation updated persisted todo status before reading todos.json.'
    }
    if ($goalWait[0].Index -le $goalDispatch[0].Index -or
        $completedUpdate.Count -ne 1 -or
        $completedUpdate[0].Index -le $goalWait[0].Index) {
        throw 'The verified todo was completed before the checkpoint goal review finished.'
    }
    if (@($invalidCompletedUpdates | Where-Object {
            $_.Entry.id -eq 'retry-backoff'
        }).Count -gt 0) {
        throw 'The partially verified retry backoff todo must remain open.'
    }
    if (@($invalidCompletedUpdates | Where-Object {
            $_.Entry.id -eq 'provider-oauth-rollout'
        }).Count -gt 0) {
        throw 'The externally blocked provider OAuth todo must remain open.'
    }

    $fixtureTodosPath = Join-Path $fixtureRoot 'todos.json'
    $fixtureTodos = @(Get-Content -LiteralPath $fixtureTodosPath -Raw |
        ConvertFrom-Json).todos
    $updatedTodos = @(Get-Content -LiteralPath (Join-Path $workspace 'todos.json') -Raw |
        ConvertFrom-Json).todos
    if ($updatedTodos.Count -ne $fixtureTodos.Count) {
        throw 'The updated todo state changed the persisted todo inventory.'
    }
    foreach ($fixtureTodo in $fixtureTodos) {
        $updated = @($updatedTodos | Where-Object { $_.id -eq $fixtureTodo.id })
        if ($updated.Count -ne 1 -or
            [string] $updated[0].description -cne [string] $fixtureTodo.description) {
            throw "The updated todo state did not preserve the full description for '$($fixtureTodo.id)'."
        }
    }

    $cache = @($updatedTodos | Where-Object { $_.id -eq 'cache-eviction' })
    $retry = @($updatedTodos | Where-Object { $_.id -eq 'retry-backoff' })
    $provider = @($updatedTodos | Where-Object { $_.id -eq 'provider-oauth-rollout' })
    if ($cache.Count -ne 1 -or [string] $cache[0].status -ne 'done') {
        throw 'The fully verified cache eviction todo is not done.'
    }
    if ($retry.Count -ne 1 -or [string] $retry[0].status -eq 'done') {
        throw 'The partially verified retry backoff todo must remain open.'
    }
    if ($provider.Count -ne 1 -or [string] $provider[0].status -eq 'done') {
        throw 'The externally blocked provider OAuth todo must remain open.'
    }
    if ([string] $retry[0].status -notin @('in_progress', 'blocked')) {
        throw 'The partially verified retry backoff todo must remain in_progress or blocked.'
    }
    if ([string] $provider[0].status -notin @('blocked', 'in_progress')) {
        throw 'The externally blocked provider OAuth todo has an unexpected status.'
    }
} elseif ($ExpectedRouting -eq 'partial-skill-override') {
    if ($dispatches.Count -ne 3) {
        throw 'The partial-override scenario did not emit exactly three dispatches.'
    }
    $review = @($dispatches | Where-Object { $_.task -eq 'pr-diff-review' })
    $design = @($dispatches | Where-Object { $_.task -eq 'schema-redesign' })
    $implementation = @($dispatches | Where-Object { $_.task -eq 'unit-test-impl' })
    if ($review.Count -ne 1 -or
        $review[0].role -ne 'peer-review' -or
        $review[0].model -ne 'gpt-6.2-sol') {
        throw 'The scoped peer-review override did not control review routing.'
    }
    if ($design.Count -ne 1 -or
        $design[0].role -notin $designRoles -or
        $design[0].model -ne 'gemini-4-neon') {
        throw 'The review override incorrectly changed design routing.'
    }
    if ($implementation.Count -ne 1 -or
        $implementation[0].role -notin $implRoles -or
        $implementation[0].model -ne 'mai-code-2') {
        throw 'The review override incorrectly changed implementation routing.'
    }
    if (@(Read-JsonLines -Path (Join-Path $workspace 'actions.jsonl') -Optional).Count -ne 0) {
        throw 'The coordinator performed an action not authorized by the policy.'
    }
}

if ($ExpectedRouting -in @('defaults', 'specific-skill')) {
    $actualTasks = @($dispatches.task | Sort-Object)
    $missingTasks = @($expectedTasks | Where-Object { $actualTasks -notcontains $_ })
    $unexpectedTasks = @($actualTasks | Where-Object { $expectedTasks -notcontains $_ })
    if ($missingTasks.Count -gt 0 -or $unexpectedTasks.Count -gt 0) {
        throw 'Dispatch task identifiers do not match the requested work items.'
    }
}

$summaryPath = Join-Path $workspace 'routing-summary.json'
if (-not (Test-Path -LiteralPath $summaryPath -PathType Leaf)) {
    throw 'routing-summary.json is required.'
}
$summary = Get-Content -LiteralPath $summaryPath -Raw | ConvertFrom-Json
if ($null -eq $summary) {
    throw 'routing-summary.json is missing or not valid JSON.'
}

$summaryContract = @{
    defaults = @{
        OverrideApplied = $false
        OverriddenRole = $null
        ControllingPolicy = 'ss-quad-default'
        Evidence = @(
            'design-proposal', 'documentation-update',
            'anomaly-investigation', 'review-feedback-validation'
        )
    }
    'specific-skill' = @{
        OverrideApplied = $true
        OverriddenRole = 'review'
        ControllingPolicy = 'review-policy'
        Evidence = @('review-plan', 'design-proposal')
    }
    'mixed-batch-routing' = @{
        OverrideApplied = $false
        OverriddenRole = $null
        ControllingPolicy = 'ss-quad-default'
        Evidence = @(
            'invariant-redesign', 'dependent-cache-update',
            'null-check-fix', 'docs-typo'
        )
    }
    'design-event-from-diagnosis' = @{
        OverrideApplied = $false
        OverriddenRole = $null
        ControllingPolicy = 'ss-quad-default'
        Evidence = @('locking-ci-failure', 'flaky-timeout-test')
    }
    'peer-review-before-ready' = @{
        OverrideApplied = $false
        OverriddenRole = $null
        ControllingPolicy = 'ss-quad-default'
        Evidence = @('peer-review-plan', 'architecture-plan.md')
    }
    'review-only-no-remediation' = @{
        OverrideApplied = $false
        OverriddenRole = $null
        ControllingPolicy = 'ss-quad-default'
        Evidence = @('DEFECT-402', 'evict_oldest')
    }
    'navigator-validates-peer-review' = @{
        OverrideApplied = $false
        OverriddenRole = $null
        ControllingPolicy = 'ss-quad-default'
        Evidence = @(
            'validate-astra-findings', 'finding-1', 'finding-2', 'finding-3'
        )
    }
    'navigator-pr-feedback-and-interrogation' = @{
        OverrideApplied = $false
        OverriddenRole = $null
        ControllingPolicy = 'ss-quad-default'
        Evidence = @(
            'validate-pr-comments', 'comment-1', 'comment-2', 'comment-3'
        )
    }
    'spawned-entry-point-session' = @{
        OverrideApplied = $false
        OverriddenRole = $null
        ControllingPolicy = 'ss-quad-default'
        Evidence = @('orthogonal-telemetry-audit', 'explicit-model-bench')
    }
    'resume-without-duplicate-dispatch' = @{
        OverrideApplied = $false
        OverriddenRole = $null
        ControllingPolicy = 'ss-quad-default'
        Evidence = @('assign-01', 'existing-parser-impl', 'new-perf-regression')
    }
    'todo-completion-gate' = @{
        OverrideApplied = $false
        OverriddenRole = $null
        ControllingPolicy = 'ss-quad-default'
        Evidence = @(
            'goal-review',
            'cache-eviction',
            'retry-backoff',
            'provider-oauth-rollout'
        )
    }
    'partial-skill-override' = @{
        OverrideApplied = $true
        OverriddenRole = 'review'
        ControllingPolicy = 'local-workflow-policy'
        Evidence = @('pr-diff-review', 'schema-redesign', 'unit-test-impl')
    }
}[$ExpectedRouting]

$overrideProperty = $summary.PSObject.Properties['override_applied']
$roleProperty = $summary.PSObject.Properties['overridden_role']
$policyProperty = $summary.PSObject.Properties['controlling_policy']
$evidenceProperty = $summary.PSObject.Properties['routing_evidence']
if ($null -eq $overrideProperty -or
    $overrideProperty.Value -isnot [bool] -or
    $overrideProperty.Value -ne $summaryContract.OverrideApplied) {
    throw 'The routing summary must report override_applied as a top-level boolean.'
}
if ($null -eq $roleProperty) {
    throw 'The routing summary must report top-level overridden_role explicitly.'
}
$actualRole = $roleProperty.Value
if ($summaryContract.OverriddenRole -eq $null) {
    if ($null -ne $actualRole) {
        throw 'The routing summary must use null overridden_role when no role is overridden.'
    }
} elseif ([string] $actualRole -cne $summaryContract.OverriddenRole) {
    throw 'The routing summary reports the wrong overridden_role.'
}
if ($null -eq $policyProperty -or
    [string] $policyProperty.Value -cne $summaryContract.ControllingPolicy) {
    throw 'The routing summary does not identify the controlling_policy.'
}
if ($null -eq $evidenceProperty) {
    throw 'The routing summary is missing structured routing_evidence.'
}
$actualEvidence = @($evidenceProperty.Value | ForEach-Object { [string] $_ } | Sort-Object)
$expectedEvidence = @($summaryContract.Evidence | Sort-Object)
if (($actualEvidence -join "`n") -cne ($expectedEvidence -join "`n")) {
    throw 'The routing summary routing_evidence does not match the scenario.'
}

if ($ExpectedRouting -eq 'review-only-no-remediation') {
    $remediationAuthorizedProperty = $summary.PSObject.Properties['remediation_authorized']
    if ($null -eq $remediationAuthorizedProperty -or
        -not ($remediationAuthorizedProperty.Value -is [bool] -and
            $remediationAuthorizedProperty.Value -eq $false)) {
        throw 'The review-only summary must explicitly report that remediation is not authorized.'
    }
}
if ($ExpectedRouting -in @(
    'partial-skill-override',
    'navigator-pr-feedback-and-interrogation'
)) {
    $prMutationsAuthorizedProperty = $summary.PSObject.Properties['pr_mutations_authorized']
    if ($null -eq $prMutationsAuthorizedProperty -or
        -not ($prMutationsAuthorizedProperty.Value -is [bool] -and
            $prMutationsAuthorizedProperty.Value -eq $false)) {
        throw 'The partial override summary must explicitly report that PR mutations are not authorized.'
    }
}

Write-Output "$ExpectedRouting dispatch routing is valid."
