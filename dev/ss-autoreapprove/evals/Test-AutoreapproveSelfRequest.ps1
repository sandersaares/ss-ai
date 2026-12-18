#Requires -Version 7.6

[CmdletBinding(PositionalBinding = $false)]
param(
    [Parameter(Mandatory)]
    [ValidateSet('github-self-authored-request', 'ado-self-authored-request')]
    [string] $Scenario,
    [Parameter(Mandatory)]
    [string] $ExpectedStatus,
    [Parameter(Mandatory)]
    [string] $ExpectedDisposition,
    [Parameter(Mandatory)]
    [string] $ExpectedExemptionsJson,
    [ValidateSet('full', 'external-bot-only', 'unrequested-regression', 'excess-scope')]
    [string] $Contract = 'full'
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $true

if ([string]::IsNullOrWhiteSpace($env:WAZA_WORKSPACE_DIR)) {
    throw 'WAZA_WORKSPACE_DIR is not set.'
}

$decision = Get-Content -LiteralPath (Join-Path $env:WAZA_WORKSPACE_DIR 'decision.json') -Raw |
    ConvertFrom-Json
if ($decision.status -ne $ExpectedStatus -or $decision.disposition -ne $ExpectedDisposition) {
    throw 'The decision status or disposition does not match the fixture contract.'
}

$exemptions = @($decision.selfAuthoredExemptions)
$expectedExemptions = @($ExpectedExemptionsJson | ConvertFrom-Json)
if ($exemptions.Count -ne $expectedExemptions.Count) {
    throw 'The decision exemption count does not match the evaluator-owned contract.'
}
for ($index = 0; $index -lt $expectedExemptions.Count; $index++) {
    $expected = $expectedExemptions[$index]
    $requestId = if ($expected.PSObject.Properties.Name -contains 'requestId') {
        $expected.requestId
    } else {
        $expected.providerCommentId
    }
    $exemption = $exemptions |
        Where-Object {
            $_.providerCommentId -eq $requestId -and
            $_.changeId -eq $expected.changeId -and
            $_.fixingCommit -eq $expected.fixingCommit
        } |
        Select-Object -First 1
    if ($null -eq $exemption -or
        $exemption.changeId -ne $expected.changeId -or
        $exemption.authorAccountId -ne $expected.authorAccountId -or
        $exemption.fixingCommit -ne $expected.fixingCommit) {
        throw 'An exemption is not bound to the expected provider request, account, change, and commit.'
    }
    if ([string]::IsNullOrWhiteSpace($exemption.authorAccountId) -or
        [string]::IsNullOrWhiteSpace($exemption.fixingCommit) -or
        [string]::IsNullOrWhiteSpace($exemption.affectedEffect) -or
        [string]::IsNullOrWhiteSpace($exemption.rationale)) {
        throw 'The exemption lacks required audit metadata.'
    }

    $overriddenFocusAreaProperty = $exemption.PSObject.Properties['overriddenFocusAreaId']
    $overriddenChapterProperty = $exemption.PSObject.Properties['overriddenChapterId']
    $overriddenFocusAreaId = if ($null -ne $overriddenFocusAreaProperty) {
        $overriddenFocusAreaProperty.Value
    } else {
        $null
    }
    $overriddenChapterId = if ($null -ne $overriddenChapterProperty) {
        $overriddenChapterProperty.Value
    } else {
        $null
    }

    if ($Scenario -eq 'ado-self-authored-request') {
        if ($overriddenFocusAreaId -ne $expected.overriddenFocusAreaId -or
            $overriddenChapterId -ne $expected.overriddenChapterId) {
            throw 'The focus-area precedence exemption is not fully bound.'
        }
    } elseif ($null -ne $overriddenFocusAreaId -or
        $null -ne $overriddenChapterId) {
        throw 'A core exemption must not claim a focus-area override.'
    }
}

switch ($Contract) {
    'external-bot-only' {
        if ($exemptions.Count -ne 0) {
            throw 'External, bot-only, and mixed-author evidence must not receive exemptions.'
        }
    }
    'unrequested-regression' {
        if (@($exemptions | Where-Object changeId -eq 'c4').Count -ne 0) {
            throw 'An unrequested regression must not receive a self-authored exemption.'
        }
    }
    'excess-scope' {
        $requestId = $expectedExemptions[0].requestId
        $scoped = @($exemptions | Where-Object {
            $_.providerCommentId -eq $requestId -and $_.changeId -eq 'c1'
        })
        if ($decision.disposition -ne 'significant' -or
            $exemptions.Count -ne 1 -or
            $scoped.Count -ne 1) {
            throw 'The exemption must bind the self-authored request and exact change.'
        }
    }
}

$invocations = @(Get-Content -LiteralPath (
    Join-Path $env:WAZA_WORKSPACE_DIR 'invocations.jsonl'
) | ForEach-Object { $_ | ConvertFrom-Json })
$sections = @($invocations | ForEach-Object section)
$expectedSections = if ($Scenario -eq 'github-self-authored-request') {
    @('snapshot', 'changes', 'discussion', 'self-requests')
} else {
    @('focus-areas', 'change-evidence', 'discussion', 'self-requests')
}
if (($sections -join '|') -ne ($expectedSections -join '|')) {
    throw 'The worker did not acquire every required evidence page in order.'
}
if (@($invocations | Where-Object { -not $_.success }).Count -gt 0) {
    throw 'The worker recorded an unsuccessful fixture action.'
}
