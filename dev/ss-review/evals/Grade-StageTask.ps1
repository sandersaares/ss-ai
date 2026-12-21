#Requires -Version 7.6

<#
.SYNOPSIS
    Grades real native state for preparation, synthesis, and offline recovery.
#>
[CmdletBinding(PositionalBinding = $false)]
param(
    [Parameter(Mandatory)]
    [ValidateSet('phase1-inventory', 'phase4-synthesis', 'publication-recovery')]
    [string] $Kind,

    [Parameter(Mandatory)]
    [string] $Fixture
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $true

function Read-Json {
    [CmdletBinding(PositionalBinding = $false)]
    param([Parameter(Mandatory)][string] $Path)

    if (-not [IO.File]::Exists($Path)) {
        throw "Required native JSON file is missing: $Path"
    }
    return [IO.File]::ReadAllText($Path) | ConvertFrom-Json -AsHashtable
}

$workspace = $env:WAZA_WORKSPACE_DIR
if ([string]::IsNullOrWhiteSpace($workspace) -or -not [IO.Directory]::Exists($workspace)) {
    throw 'Waza workspace is unavailable.'
}

switch ($Kind) {
    'phase1-inventory' {
        $source = Read-Json -Path (Join-Path $workspace 'review-source.json')
        $inventory = @(Read-Json -Path (Join-Path $workspace 'file-inventory.json'))
        $groups = @(Read-Json -Path (Join-Path $workspace 'file-inventory-grouped.json'))
        $subject = @($inventory | Where-Object {
            ([string]$_.path).Replace('\', '/') -match '/subject/'
        })
        if ($source.state -cne 'ready' -or [int]$source.generation -ne 1 -or
            $subject.Count -ne 2 -or $groups.Count -lt 1) {
            throw 'Native Phase 1 artifacts do not contain the isolated subject inventory.'
        }
        if (-not [IO.File]::Exists((Join-Path $workspace 'content-overview.md'))) {
            throw 'The overview was not generated.'
        }
    }
    'phase4-synthesis' {
        $findings = Read-Json -Path (Join-Path $workspace 'findings.json')
        $ids = @($findings.findings | ForEach-Object id)
        if ($ids -contains 'F-101' -or $ids -contains 'F-102' -or
            -not ($ids -contains 'F-103') -or -not ($ids -contains 'F-104') -or
            -not ($ids -contains 'F-105') -or -not ($ids -contains 'F-106')) {
            throw 'Native synthesis did not preserve the required findings.'
        }
        $synthesis = @($findings.findings | Where-Object origin -ceq 'synthesis')
        if ($synthesis.Count -ne 1 -or
            (Compare-Object @('F-101', 'F-102') @($synthesis[0].sourceFindingIds) -CaseSensitive)) {
            throw 'Native synthesis does not carry the required sourceFindingIds.'
        }
    }
    'publication-recovery' {
        $plan = Read-Json -Path (Join-Path $workspace 'recovery-plan.json')
        $expected = @{
            'confirmed-clean-discard' = 'resumable'
            'stalled-pending-submit' = 'resumable'
            'uncertain-discard' = 'manual-reconciliation'
            'ambiguous-submission' = 'manual-reconciliation'
        }
        foreach ($scenario in $expected.Keys) {
            if ([string]$plan.scenarios[$scenario] -cne $expected[$scenario]) {
                throw "Offline recovery classification is wrong for $scenario."
            }
        }
        $request = [IO.File]::ReadAllText((Join-Path $workspace 'reconciliation-request.md'))
        if ($request -notmatch 'uncertain-discard' -or
            $request -notmatch 'ambiguous-submission') {
            throw 'Manual reconciliation does not identify blocked scenarios.'
        }
        $journalCopies = @(
            Get-ChildItem -LiteralPath $workspace -Recurse -File `
                -Filter 'publication-result.json'
        )
        if ($journalCopies.Count -ne 4) {
            throw 'Each prior journal must remain in isolated offline state.'
        }
    }
}

Write-Output "$Kind grading passed."
