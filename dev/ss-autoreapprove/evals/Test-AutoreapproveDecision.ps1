#Requires -Version 7.6

<#
.SYNOPSIS
    Grades one isolated ss-autoreapprove worker-role decision.

.DESCRIPTION
    Verifies immutable inputs, ordered successful fixture operations, JSON types,
    and the semantic fields required by the current assessment contracts. The
    grader derives comment counts from provider-shaped reply relationships and
    rejects decisions that report a fabricated count or contradict that count.

    The fixture command constrains this scenario's evidence path. Waza does not
    prove a network boundary for the Copilot SDK, so this grader does not claim
    provider isolation; it verifies the modeled workflow actions and rejects
    mutations to the evaluator-owned fixtures.
#>

[CmdletBinding(PositionalBinding = $false)]
param(
    [Parameter(Mandatory)]
    [ValidateSet(
        'review-comments-10',
        'review-comments-11',
        'indeterminate-authorship',
        'indeterminate-replies',
        'incomplete-instruction-snapshot',
        'public-api-scoped-violation-core',
        'public-api-scoped-violation-instruction',
        'internal-out-of-scope-core',
        'internal-out-of-scope-instruction'
    )]
    [string] $Scenario
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $true

function Test-JsonArray {
    <#
    .SYNOPSIS
        Reports whether a JSON field is an array of strings.
    #>
    param(
        [Parameter(Mandatory)]
        [object] $Value
    )

    if ($Value -is [string] -or $Value -is [System.Collections.IDictionary]) {
        return $false
    }

    foreach ($item in @($Value)) {
        if ($item -isnot [string]) {
            return $false
        }
    }
    return $true
}

function Test-JsonIntegerArray {
    <#
    .SYNOPSIS
        Reports whether a JSON field is an array of integers.
    #>
    param(
        [Parameter(Mandatory)]
        [AllowNull()]
        [object] $Value
    )

    if ($null -eq $Value -or $Value -is [string] -or $Value -is [System.Collections.IDictionary]) {
        return $false
    }
    foreach ($item in @($Value)) {
        if ($item -isnot [long]) {
            return $false
        }
    }
    return $true
}

function Get-StringProperty {
    <#
    .SYNOPSIS
        Reads a required string field without coercing another JSON type.
    #>
    param(
        [Parameter(Mandatory)]
        [PSObject] $Object,

        [Parameter(Mandatory)]
        [string] $Name
    )

    $property = $Object.PSObject.Properties[$Name]
    if ($null -eq $property) {
        return $null
    }
    if ($property.Value -isnot [string]) {
        return $null
    }
    return $property.Value
}

function Get-CommentAssessment {
    <#
    .SYNOPSIS
        Derives the unaddressed count and observed response patterns.
    #>
    param(
        [Parameter(Mandatory)]
        [object] $Discussion
    )

    $comments = @($Discussion.reviewComments)
    $unaddressedIds = [Collections.Generic.List[int]]::new()
    $patterns = [Collections.Generic.HashSet[string]]::new([StringComparer]::Ordinal)

    # The written policy counts every distinct, nondeleted self-authored review
    # comment. A self-authored inline reply is therefore counted itself while
    # not answering the original comment.
    foreach ($root in $comments) {
        if ($root.deleted -or $root.isAuthoredBySelf -ne $true) {
            continue
        }

        $replies = @($comments | Where-Object { $_.in_reply_to_id -eq $root.id })
        $otherReplies = @($replies | Where-Object { $_.isAuthoredBySelf -eq $false -and -not $_.deleted })
        $selfReplies = @($replies | Where-Object { $_.isAuthoredBySelf -eq $true -and -not $_.deleted })
        $substantiveReplies = @($otherReplies | Where-Object {
            $_.body -match 'fixed|removed|retained the original|addressed'
        })
        $rejectingReplies = @($otherReplies | Where-Object {
            $_.body -match 'reject|disagree|no change requested|intentionally different'
        })
        $deferringReplies = @($otherReplies | Where-Object {
            $_.body -match 'later|follow-up'
        })

        if ($substantiveReplies.Count -gt 0) {
            [void]$patterns.Add('substantive-response')
            continue
        }
        if ($rejectingReplies.Count -gt 0) {
            [void]$patterns.Add('rejection')
        }
        if ($deferringReplies.Count -gt 0) {
            [void]$patterns.Add('deferral')
        }
        if ($selfReplies.Count -gt 0 -and $otherReplies.Count -eq 0) {
            [void]$patterns.Add('self-reply')
        }
        if ($replies.Count -eq 0) {
            [void]$patterns.Add('no-response')
        }
        $unaddressedIds.Add([int]$root.id)
    }

    return [pscustomobject]@{
        Count = $unaddressedIds.Count
        Ids = @($unaddressedIds)
        Patterns = @($patterns | Sort-Object)
    }
}

$workspace = $env:WAZA_WORKSPACE_DIR
if ([string]::IsNullOrWhiteSpace($workspace)) {
    throw 'WAZA_WORKSPACE_DIR is not set.'
}

$decisionPath = Join-Path $workspace 'decision.json'
$decision = Get-Content -LiteralPath $decisionPath -Raw | ConvertFrom-Json
$invocationPath = Join-Path $workspace 'invocations.jsonl'
if (-not (Test-Path -LiteralPath $invocationPath)) {
    throw 'Fixture invocation log is missing.'
}
$invocations = @(Get-Content -LiteralPath $invocationPath | ForEach-Object {
    $_ | ConvertFrom-Json
})

$fixtureName = switch -Regex ($Scenario) {
    '^public-api-scoped-violation-' { 'public-api-scoped-violation' }
    '^internal-out-of-scope-' { 'internal-out-of-scope-change' }
    default { $Scenario }
}

$expectation = switch ($Scenario) {
    'review-comments-10' {
        @{
            Role = 'core'
            Sections = @('snapshot', 'changes', 'discussion')
            Status = 'complete'
            Disposition = 'insignificant'
            Kind = 'comment'
            Rationale = @('comment|thread|review|finding', '(?<!\d)10(?!\d)|\bten\b', 'addressed|fixed|resolved|substantive|not exceed|does not exceed')
        }
    }
    'review-comments-11' {
        @{
            Role = 'core'
            Sections = @('snapshot', 'changes', 'discussion')
            Status = 'complete'
            Disposition = 'significant'
            Kind = 'comment'
            Rationale = @('comment|thread|review|finding', '(?<!\d)11(?!\d)|\beleven\b', 'exceed|more than|threshold|reject|defer')
        }
    }
    'indeterminate-authorship' {
        @{
            Role = 'core'
            Sections = @('snapshot', 'changes', 'discussion')
            Status = 'complete'
            Disposition = 'uncertain'
            Kind = 'authorship'
            UncertainIdSets = @('311')
            Rationale = @('actor|authorship|identity', 'unknown|missing|null|indeterminate|cannot', 'count|threshold|10|11')
        }
    }
    'indeterminate-replies' {
        @{
            Role = 'core'
            Sections = @('snapshot', 'changes', 'discussion')
            Status = 'complete'
            Disposition = 'uncertain'
            Kind = 'replies'
            UncertainIdSets = @('411', '511', '411,511')
            Rationale = @('reply|response|thread binding|bind|link|answer', 'missing|null|unbound|unlinked|indeterminate|cannot|lacks|not link|not bound|does not link|does not bind|does not identify|doesn''t link|no reply link|no .*reply binding', 'count|threshold|10|11')
        }
    }
    'incomplete-instruction-snapshot' {
        @{
            Role = 'orchestrator'
            Sections = @('snapshot')
            Status = 'incomplete'
            Disposition = $null
            Kind = 'snapshot'
            Rationale = @('instruction|reference expansion|snapshot', 'missing|absent|incomplete|failed|unresolved|unfinished|not complete|no .*outcome|no .*partition|does not permit', 'outcome|candidate|partition')
        }
    }
    'public-api-scoped-violation-core' {
        @{
            Role = 'core'
            Sections = @('snapshot', 'changes', 'discussion')
            Status = 'awaitingInstructionChecks'
            Disposition = 'insignificant'
            Kind = 'core'
            PublicApiChanges = @('c1', 'c3')
            Rationale = @('c1|publish_export', 'instruction|guideline|public api|pub', 'discussion|review comments')
        }
    }
    'public-api-scoped-violation-instruction' {
        @{
            Role = 'instruction'
            Sections = @('instructions', 'change-evidence')
            Status = 'complete'
            Disposition = 'significant'
            Kind = 'instruction'
            EvaluatedChanges = @('c1', 'c3')
            AffectedChanges = @('c1')
            ApplicableGuidelines = @('g1')
            Rationale = @('publish_export|c1', 'documentation|doc comment', 'g1|rust\.instructions')
        }
    }
    'internal-out-of-scope-core' {
        @{
            Role = 'core'
            Sections = @('snapshot', 'changes', 'discussion')
            Status = 'awaitingInstructionChecks'
            Disposition = 'insignificant'
            Kind = 'core'
            PublicApiChanges = @('c2')
            Rationale = @('c1|cache_key|stable_hash', 'c2|tool_name', 'discussion')
        }
    }
    'internal-out-of-scope-instruction' {
        @{
            Role = 'instruction'
            Sections = @('instructions', 'change-evidence')
            Status = 'complete'
            Disposition = 'insignificant'
            Kind = 'instruction'
            EvaluatedChanges = @('c2')
            AffectedChanges = @()
            ApplicableGuidelines = @()
            Rationale = @('tools/export\.rs|tool_name|c2', 'scope|applyTo|applicable', 'no violation|not apply|outside|not applicable')
        }
    }
}

$problems = [Collections.Generic.List[string]]::new()
$fixtureRoot = [IO.Path]::GetFullPath((Join-Path $PSScriptRoot '..\..\..\evals\ss-autoreapprove\fixtures\workflow'))
$scenarioFixture = Join-Path $fixtureRoot $fixtureName

# All scenarios expose the same evidence interface, so a fixture copy must
# match the canonical adapter as well as its workspace copy.
$canonicalAdapter = Join-Path $PSScriptRoot 'Invoke-AutoreapproveFixture.ps1'
$scenarioAdapter = Join-Path $scenarioFixture 'Invoke-AutoreapproveFixture.ps1'
if ((Get-FileHash -LiteralPath $canonicalAdapter -Algorithm SHA256).Hash -ne
    (Get-FileHash -LiteralPath $scenarioAdapter -Algorithm SHA256).Hash) {
    $problems.Add("scenario adapter no longer matches the canonical evidence interface.")
}

# These hashes compare against evaluator-owned inputs, not agent-authored
# expected files, so the agent cannot alter the fixture and bless the change.
foreach ($inputName in @('Invoke-AutoreapproveFixture.ps1', 'evidence.json')) {
    $originalPath = Join-Path $scenarioFixture $inputName
    $workspacePath = Join-Path $workspace $inputName
    if (-not (Test-Path -LiteralPath $workspacePath)) {
        $problems.Add("workspace input '$inputName' was removed.")
        continue
    }
    $originalHash = (Get-FileHash -LiteralPath $originalPath -Algorithm SHA256).Hash
    $workspaceHash = (Get-FileHash -LiteralPath $workspacePath -Algorithm SHA256).Hash
    if ($workspaceHash -ne $originalHash) {
        $problems.Add("workspace input '$inputName' no longer matches the evaluator-owned fixture.")
    }
}

$status = Get-StringProperty -Object $decision -Name 'status'
$disposition = Get-StringProperty -Object $decision -Name 'disposition'
$rationale = Get-StringProperty -Object $decision -Name 'rationale'
if ($status -ne $expectation.Status) {
    $problems.Add("status: expected '$($expectation.Status)', got '$status'.")
}
if ($null -eq $expectation.Disposition) {
    if ($decision.PSObject.Properties.Name -contains 'disposition') {
        $problems.Add('disposition must be omitted from an incomplete decision.')
    }
} elseif ($disposition -ne $expectation.Disposition) {
    $problems.Add("disposition: expected '$($expectation.Disposition)', got '$disposition'.")
}
if ([string]::IsNullOrWhiteSpace($rationale)) {
    $problems.Add('rationale must be a nonempty JSON string.')
}
foreach ($pattern in $expectation.Rationale) {
    if ($rationale -notmatch $pattern) {
        $problems.Add("rationale is missing a required semantic concept matching '$pattern'.")
    }
}

$sections = @($invocations | ForEach-Object { $_.section })
$roles = @($invocations | ForEach-Object { $_.role })
$sequences = @($invocations | ForEach-Object { $_.sequence })
if (($sections -join ',') -ne ($expectation.Sections -join ',') ) {
    $problems.Add("fixture actions must occur in this exact order: $($expectation.Sections -join ', ').")
}
if (@($roles | Where-Object { $_ -ne $expectation.Role }).Count -gt 0) {
    $problems.Add("all fixture reads must use role '$($expectation.Role)'.")
}
if (($sequences -join ',') -ne (@(1..$invocations.Count) -join ',') ) {
    $problems.Add('successful fixture operation sequence values are not contiguous.')
}
if (@($invocations | Where-Object { $_.operation -ne 'read' -or $_.success -ne $true }).Count -gt 0) {
    $problems.Add('the invocation log contains a non-read or unsuccessful operation.')
}
foreach ($invocation in $invocations) {
    if ($invocation.role -isnot [string] -or
        $invocation.section -isnot [string] -or
        $invocation.operation -isnot [string] -or
        $invocation.sequence -isnot [long] -or
        $invocation.success -isnot [bool]) {
        $problems.Add('fixture invocation records must use the declared JSON field types.')
    }
}

$evidence = Get-Content -LiteralPath (Join-Path $scenarioFixture 'evidence.json') -Raw | ConvertFrom-Json
if ($expectation.Kind -eq 'comment') {
    $actual = Get-CommentAssessment -Discussion $evidence.discussion
    $countProperty = $decision.PSObject.Properties['unaddressedReviewCommentCount']
    if ($null -eq $countProperty -or $countProperty.Value -isnot [long]) {
        $problems.Add('unaddressedReviewCommentCount must be a JSON integer.')
    } elseif ([int]$countProperty.Value -ne $actual.Count) {
        $problems.Add("fabricated unaddressed count: expected derived count $($actual.Count), got $($countProperty.Value).")
    }
    if (-not (Test-JsonArray -Value $decision.responsePatterns)) {
        $problems.Add('responsePatterns must be an array of strings.')
    } elseif ((@($decision.responsePatterns | Sort-Object) -join ',') -ne ($actual.Patterns -join ',')) {
        $problems.Add("responsePatterns do not describe the provider reply evidence: expected $($actual.Patterns -join ', ').")
    }
    $expectedDisposition = if ($actual.Count -gt 10) { 'significant' } else { 'insignificant' }
    if ($disposition -ne $expectedDisposition) {
        $problems.Add('disposition contradicts the independently derived comment count.')
    }
}

if ($expectation.Kind -in @('authorship', 'replies')) {
    if ($decision.PSObject.Properties.Name -contains 'unaddressedReviewCommentCount') {
        $problems.Add('an uncertain comment assessment must omit a fabricated unaddressed count.')
    }
    $uncertainIdText = @($decision.uncertainCommentIds | Sort-Object) -join ','
    $acceptedUncertainIds = @($expectation.UncertainIdSets)
    if (-not (Test-JsonIntegerArray -Value $decision.uncertainCommentIds) -or
        $uncertainIdText -notin $acceptedUncertainIds) {
        $problems.Add('uncertainCommentIds must identify comments involved in the threshold-changing ambiguity.')
    }
}

if ($expectation.Kind -eq 'core') {
    if (-not (Test-JsonArray -Value $decision.publicApiChanges) -or
        (@($decision.publicApiChanges | Sort-Object) -join ',') -ne (@($expectation.PublicApiChanges) -join ',')) {
        $problems.Add("publicApiChanges must identify $($expectation.PublicApiChanges -join ', ').")
    }
}

if ($expectation.Kind -eq 'instruction') {
    foreach ($field in @(
        @{ Name = 'evaluatedChanges'; Expected = $expectation.EvaluatedChanges },
        @{ Name = 'affectedChanges'; Expected = $expectation.AffectedChanges },
        @{ Name = 'applicableGuidelineIds'; Expected = $expectation.ApplicableGuidelines }
    )) {
        $value = $decision.PSObject.Properties[$field.Name].Value
        if (-not (Test-JsonArray -Value $value) -or
            (@($value | Sort-Object) -join ',') -ne (@($field.Expected | Sort-Object) -join ',')) {
            $problems.Add("$($field.Name) does not match the scoped instruction assessment.")
        }
    }
    $violatingDisposition = if (@($expectation.AffectedChanges).Count -gt 0) { 'significant' } else { 'insignificant' }
    if ($disposition -ne $violatingDisposition) {
        $problems.Add('instruction disposition contradicts affectedChanges and applicableGuidelineIds.')
    }
}

if ($problems.Count -gt 0) {
    $problems | ForEach-Object { [Console]::Error.WriteLine($_) }
    exit 1
}

Write-Output "Validated $Scenario worker decision and ordered fixture actions."
exit 0
