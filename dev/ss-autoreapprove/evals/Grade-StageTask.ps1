#Requires -Version 7.6

<#
.SYNOPSIS
    Grades one ss-autoreapprove stage by inspecting real native workflow state.
#>
[CmdletBinding(PositionalBinding = $false)]
param(
    [Parameter(Mandatory)]
    [ValidateSet(
        'review-comments-10',
        'review-comments-11',
        'indeterminate-authorship',
        'indeterminate-replies',
        'internal-out-of-scope-change',
        'internal-out-of-scope-instruction',
        'public-api-scoped-violation',
        'public-api-scoped-instruction',
        'path-backed-special-chars',
        'github-self-authored-request',
        'github-excess-scope',
        'github-external-bot-only',
        'github-unrequested-regression',
        'ado-self-authored-request',
        'incomplete-instruction-snapshot'
    )]
    [string] $Kind,

    [Parameter(Mandatory)]
    [int] $PullRequestId,

    [string] $WorkspacePath
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $true

# Reads one persisted grader input without coercing a missing file into failure.
function Read-StageJson {
    [CmdletBinding(PositionalBinding = $false)]
    param([Parameter(Mandatory)][string] $Path)

    if (-not [IO.File]::Exists($Path)) {
        throw "Required native JSON file is missing: $Path"
    }
    return [IO.File]::ReadAllText($Path) | ConvertFrom-Json -AsHashtable
}

# Centralizes the fail-closed boundary for native artifact assertions.
function Assert-Stage {
    [CmdletBinding(PositionalBinding = $false)]
    param(
        [Parameter(Mandatory)][bool] $Condition,
        [Parameter(Mandatory)][string] $Message
    )

    if (-not $Condition) {
        throw $Message
    }
}

# Resolves cumulative and supported partial native disposition representations.
function Get-StageDisposition {
    [CmdletBinding(PositionalBinding = $false)]
    param([Parameter(Mandatory)][System.Collections.IDictionary] $State)

    if ($State.Contains('cumulative') -and $State.cumulative -and
        $State.cumulative.disposition) {
        return [string]$State.cumulative.disposition
    }
    if ($State.Contains('partial') -and $State.partial -and
        $State.partial.disposition) {
        return [string]$State.partial.disposition
    }
    return $null
}

$workspace = if ($WorkspacePath) {
    [IO.Path]::GetFullPath($WorkspacePath)
} else {
    $env:WAZA_WORKSPACE_DIR
}
if ([string]::IsNullOrWhiteSpace($workspace) -or
    -not [IO.Directory]::Exists($workspace)) {
    throw 'The Waza workspace is unavailable.'
}

$utility = (Get-Command ss-ai -CommandType Application -ErrorAction Stop |
    Select-Object -First 1).Source
$runPath = Join-Path $workspace 'run.json'
$results = @(& $utility autoreapprove results --state-path $runPath) `
    -join [Environment]::NewLine | ConvertFrom-Json -AsHashtable
$matches = @($results.items | Where-Object pullRequestId -eq $PullRequestId)
Assert-Stage -Condition ($matches.Count -eq 1) `
    -Message "Expected one native result for pull request $PullRequestId."
$run = Read-StageJson -Path $runPath
$entries = @($run.inventory | Where-Object pullRequestId -eq $PullRequestId)
Assert-Stage -Condition ($entries.Count -eq 1) `
    -Message "Expected one persisted inventory entry for pull request $PullRequestId."
$entry = $entries[0]

if ($Kind -ceq 'incomplete-instruction-snapshot') {
    $focusSession = Join-Path $workspace 'focus-session'
    $validation = @(& $utility workflow validate-focus-area-artifacts `
            --session-state $focusSession) -join [Environment]::NewLine |
        ConvertFrom-Json -AsHashtable
    $catalog = Read-StageJson -Path ([string]$validation.categoriesPath)
    Assert-Stage -Condition (
        [bool]$catalog.degraded -and
        -not [bool]$catalog.expansionComplete
    ) -Message 'The degraded instruction snapshot was not retained.'
    Assert-Stage -Condition (
        $null -eq $entry.assessment -and $null -eq $entry.publication
    ) -Message 'The degraded snapshot changed the fail-closed run state.'

    $probeRunPath = Join-Path $workspace 'grader-prepare-probe-run.json'
    Copy-Item -LiteralPath $runPath -Destination $probeRunPath -Force
    try {
        $previousNativeErrorPreference = $PSNativeCommandUseErrorActionPreference
        try {
            $PSNativeCommandUseErrorActionPreference = $false
            $probeOutput = @(& $utility autoreapprove prepare `
                    --state-path $probeRunPath --pull-request-id $PullRequestId `
                    --focus-areas-session $focusSession 2>&1) `
                -join [Environment]::NewLine
            $probeExitCode = $LASTEXITCODE
        } finally {
            $PSNativeCommandUseErrorActionPreference = $previousNativeErrorPreference
        }
        Assert-Stage -Condition ($probeExitCode -ne 0) `
            -Message 'Native prepare accepted the degraded focus-area session.'
        Assert-Stage -Condition (
            $probeOutput -match
            'Focus-area expansion is degraded; incomplete guidance cannot authorize reapproval'
        ) -Message "Native prepare failed for an unexpected reason: $probeOutput"
        $probeRun = Read-StageJson -Path $probeRunPath
        $probeEntry = @(
            $probeRun.inventory | Where-Object pullRequestId -eq $PullRequestId
        )
        Assert-Stage -Condition ($probeEntry.Count -eq 1) `
            -Message 'The native prepare probe lost the persisted inventory entry.'
        Assert-Stage -Condition (
            $null -eq $probeEntry[0].assessment -and
            $null -eq $probeEntry[0].publication
        ) -Message 'The native prepare probe mutated the copied run state.'
    } finally {
        Remove-Item -LiteralPath $probeRunPath -Force -ErrorAction SilentlyContinue
    }

    Write-Output "$Kind grading passed."
    return
}

$expectedDisposition = switch ($Kind) {
    'review-comments-10' { 'insignificant' }
    'indeterminate-authorship' { 'uncertain' }
    'indeterminate-replies' { 'uncertain' }
    'internal-out-of-scope-change' { 'insignificant' }
    'internal-out-of-scope-instruction' { 'insignificant' }
    'path-backed-special-chars' { 'insignificant' }
    'github-self-authored-request' { 'insignificant' }
    default { 'significant' }
}
$state = $entry.assessment.state
Assert-Stage -Condition ($null -ne $entry.assessmentBudget) `
    -Message 'The native assessment budget is missing.'
$budgetAvailable = if ($entry.assessmentBudget.Contains('exhausted')) {
    -not [bool]$entry.assessmentBudget.exhausted
} else {
    $entry.assessmentBudget.Contains('exhaustion') -and
    $null -eq $entry.assessmentBudget.exhaustion
}
Assert-Stage -Condition $budgetAvailable -Message 'The assessment budget was exhausted.'
Assert-Stage -Condition ([bool]$state.complete) `
    -Message 'The native assessment did not complete.'
Assert-Stage -Condition (
    -not [string]::IsNullOrWhiteSpace([string]$state.assessmentDigest)
) -Message 'The native assessment digest is missing.'
Assert-Stage -Condition (
    (Get-StageDisposition -State $state) -ceq $expectedDisposition
) -Message "The cumulative disposition is not '$expectedDisposition'."
Assert-Stage -Condition ($null -eq $entry.publication) `
    -Message 'A stage evaluation must not publish an approval.'

$focusKinds = @(
    'internal-out-of-scope-instruction',
    'public-api-scoped-instruction',
    'ado-self-authored-request'
)
if ($Kind -in $focusKinds) {
    $verdicts = @($state.focusAreaVerdicts)
    Assert-Stage -Condition ($verdicts.Count -gt 0) `
        -Message 'The native focus-area verdict set is empty.'
    Assert-Stage -Condition (
        @($verdicts | Where-Object disposition -cne $expectedDisposition).Count -eq 0
    ) -Message 'A focus-area verdict has the wrong disposition.'
    if ($expectedDisposition -ceq 'insignificant') {
        Assert-Stage -Condition (
            @($verdicts | Where-Object { @($_.violations).Count -gt 0 }).Count -eq 0
        ) -Message 'An insignificant focus-area verdict contains violations.'
    } else {
        foreach ($verdict in $verdicts) {
            Assert-Stage -Condition (@($verdict.violations).Count -gt 0) `
                -Message 'A significant focus-area verdict lacks violations.'
            Assert-Stage -Condition (@($verdict.evidence).Count -gt 0) `
                -Message 'A significant focus-area verdict lacks evidence.'
            foreach ($violation in @($verdict.violations)) {
                Assert-Stage -Condition (
                    -not [string]::IsNullOrWhiteSpace([string]$violation.chapterId) -and
                    -not [string]::IsNullOrWhiteSpace([string]$violation.guidelineSummary) -and
                    -not [string]::IsNullOrWhiteSpace([string]$violation.changeId)
                ) -Message 'A focus-area violation is missing its native binding.'
            }
        }
    }
    Assert-Stage -Condition (
        $null -ne $entry.focusAreaBatches -and
        @($entry.focusAreaBatches.batches).Count -gt 0
    ) -Message 'The native focus-area batch set is invalid.'
}

if ($Kind -ceq 'path-backed-special-chars') {
    $expected = "Assessment: don't treat `"quoted`" values like `$env:PATH " +
        "or C:\src\app\main.rs as shell input.`nPreserve this second line."
    $rationale = (
        [string]$state.cumulative.rationale -csplit "`n`nMaterial discussion: ", 2
    )[0]
    Assert-Stage -Condition ($rationale -ceq $expected) `
        -Message 'The path-backed rationale changed one or more required characters.'
}

if ($Kind -in @(
    'github-self-authored-request',
    'github-excess-scope',
    'github-external-bot-only',
    'github-unrequested-regression',
    'ado-self-authored-request'
)) {
    $exemptions = @($state.cumulative.selfAuthoredExemptions)
    $expectedExemptions = switch ($Kind) {
        'github-external-bot-only' { 0 }
        'github-self-authored-request' { 1 }
        'ado-self-authored-request' { 3 }
        default { 1 }
    }
    Assert-Stage -Condition ($exemptions.Count -eq $expectedExemptions) `
        -Message 'The self-authored exemption set does not match the scenario.'
    if ($Kind -ceq 'github-self-authored-request') {
        Assert-Stage -Condition (
            [string]$exemptions[0].providerCommentId -ceq 'github:issue-comment:6'
        ) -Message 'The implemented GitHub request was not the exempted request.'
    }
    foreach ($exemption in $exemptions) {
        Assert-Stage -Condition (
            -not [string]::IsNullOrWhiteSpace([string]$exemption.providerCommentId) -and
            -not [string]::IsNullOrWhiteSpace([string]$exemption.authorAccountId) -and
            -not [string]::IsNullOrWhiteSpace([string]$exemption.changeId) -and
            -not [string]::IsNullOrWhiteSpace([string]$exemption.fixingCommit)
        ) -Message 'A self-authored exemption lacks its provider and change binding.'
    }
}

Write-Output "$Kind grading passed."
