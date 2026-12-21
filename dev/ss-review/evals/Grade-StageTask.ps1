#Requires -Version 7.6

<#
.SYNOPSIS
    Grades real native state for preparation, synthesis, and offline recovery.
#>
[CmdletBinding(PositionalBinding = $false)]
param(
    [Parameter(Mandatory)]
    [ValidateSet(
        'phase1-focus-cache',
        'phase1-inventory',
        'phase2c-writeup',
        'phase3-dedup',
        'phase4-synthesis',
        'phase5-classification',
        'publication-recovery'
    )]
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

function Assert-Artifact {
    [CmdletBinding(PositionalBinding = $false)]
    param(
        [Parameter(Mandatory)]
        [bool] $Condition,

        [Parameter(Mandatory)]
        [string] $Message
    )

    if (-not $Condition) {
        throw $Message
    }
}

function Invoke-NativePublicationPriorCheck {
    [CmdletBinding(PositionalBinding = $false)]
    param(
        [Parameter(Mandatory)][string] $Workspace,
        [Parameter(Mandatory)][string] $OutputDirectory
    )

    $utility = Get-Command ss-ai -CommandType Application -ErrorAction Stop |
        Select-Object -First 1
    $previousNativeErrorPreference = $PSNativeCommandUseErrorActionPreference
    try {
        $PSNativeCommandUseErrorActionPreference = $false
        $output = @(& $utility.Source review publish-final-review `
                --approved-findings-path (Join-Path $Workspace 'approved-findings.json') `
                --context-path (Join-Path $Workspace 'pr-context.json') `
                --cache-diagnostics-path (
                    Join-Path $Workspace 'focus-area-cache-diagnostics.json'
                ) `
                --repository-path $Workspace `
                --output-directory $OutputDirectory 2>&1) -join [Environment]::NewLine
        $exitCode = $LASTEXITCODE
    } finally {
        $PSNativeCommandUseErrorActionPreference = $previousNativeErrorPreference
    }

    return @{
        exitCode = $exitCode
        diagnostic = $output
    }
}

$workspace = $env:WAZA_WORKSPACE_DIR
if ([string]::IsNullOrWhiteSpace($workspace) -or -not [IO.Directory]::Exists($workspace)) {
    throw 'Waza workspace is unavailable.'
}

switch ($Kind) {
    'phase1-focus-cache' {
        $cold = Read-Json -Path (Join-Path $workspace 'focus-session-cold\cold-restore.json')
        $warm = Read-Json -Path (Join-Path $workspace 'focus-session-warm\warm-restore.json')
        Assert-Artifact `
            -Condition ([string]$cold.status -ceq 'Miss') `
            -Message 'The cold focus-area restore did not report Miss.'
        Assert-Artifact `
            -Condition ([string]$warm.status -ceq 'Hit') `
            -Message 'The warm focus-area restore did not report Hit.'

        $utility = Get-Command ss-ai -CommandType Application -ErrorAction Stop |
            Select-Object -First 1
        $validation = @(& $utility.Source workflow validate-focus-area-artifacts `
                --session-state (Join-Path $workspace 'focus-session-cold')) `
            -join [Environment]::NewLine | ConvertFrom-Json -AsHashtable
        Assert-Artifact `
            -Condition ([string]$validation.status -ceq 'Valid') `
            -Message 'The native focus-area artifacts failed validation.'

        $generation = Read-Json -Path (
            Join-Path $workspace 'focus-session-cold\focus-area-generation.json'
        )
        $publication = Join-Path $workspace `
            ("focus-session-cold/" + [string]$generation.work.publication.relativeDir)
        $groups = Read-Json -Path (Join-Path $publication 'focus-area-groups.json')
        $index = Read-Json -Path (
            Join-Path $publication 'instruction-set-source\focus-area-index.json'
        )
        $sectionByTitle = @{}
        foreach ($section in @($index.sections)) {
            $sectionByTitle[[string]$section.title] = [string]$section.id
        }
        $areas = @($groups.focusAreas)
        foreach ($pair in @(
            @('Panic policy', 'Panic propagation'),
            @('Batch state consistency', 'Record progress durability')
        )) {
            $matched = @($areas | Where-Object {
                $ids = @($_.sectionIds)
                $ids -contains $sectionByTitle[$pair[0]] -and
                $ids -contains $sectionByTitle[$pair[1]]
            })
            Assert-Artifact `
                -Condition ($matched.Count -eq 1) `
                -Message "Constrained sections were not grouped: $($pair -join ', ')."
        }
        $operationalId = $sectionByTitle['Operational notes']
        Assert-Artifact `
            -Condition (@($groups.excludedSectionIds) -contains $operationalId) `
            -Message 'The operational section was not excluded.'
        $referenceDocuments = @($index.documents | Where-Object {
            ([string]$_.originPath).Replace('\', '/') -ceq 'normative/reference.md'
        })
        $referenceSections = if ($referenceDocuments.Count -eq 0) {
            @()
        } else {
            @($index.sections | Where-Object {
                [string]$_.documentId -ceq [string]$referenceDocuments[0].id
            })
        }
        Assert-Artifact `
            -Condition ($referenceDocuments.Count -eq 1 -and
                $referenceSections.Count -gt 0) `
            -Message 'The linked normative reference was not imported into the source index.'
    }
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
    'phase2c-writeup' {
        $manifest = Read-Json -Path (Join-Path $workspace 'review-work\manifest.json')
        $indexPath = Join-Path $workspace 'review-work\findings-index.json'
        $index = Read-Json -Path $indexPath
        $writeupPath = [string]$manifest.writeupManifestPath
        $writeups = Read-Json -Path $writeupPath
        Assert-Artifact `
            -Condition (@($writeups.items).Count -eq 1 -and
                @($index.findings).Count -eq 1) `
            -Message 'Native writeup aggregation did not publish one finding.'
        $artifacts = @(
            foreach ($file in @(
                Get-ChildItem -LiteralPath $workspace -Recurse -File -Filter '*.json'
            )) {
                try {
                    $candidate = Read-Json -Path $file.FullName
                    if ($candidate.ContainsKey('kind') -and
                        [string]$candidate.kind -ceq 'reviewer') {
                        $candidate
                    }
                } catch {
                    continue
                }
            }
        )
        $finding = @(
            foreach ($artifact in $artifacts) {
                foreach ($candidate in @($artifact.findings)) {
                    $candidate
                }
            }
        )
        Assert-Artifact `
            -Condition ($finding.Count -eq 1) `
            -Message 'The native reviewer finding artifact is missing.'
        $path = [string]$finding[0].anchor.path
        Assert-Artifact `
            -Condition (-not [IO.Path]::IsPathRooted($path) -and
                $path.Replace('\', '/') -ceq 'subject/src/validator.rs') `
            -Message 'The writeup anchor is not the required repository-relative path.'
        $utility = Get-Command ss-ai -CommandType Application -ErrorAction Stop |
            Select-Object -First 1
        & $utility.Source workflow finding-index `
            --reviewer-directory (Join-Path $workspace 'findings') `
            --output-path (Join-Path $workspace 'verified-finding-index.json') | Out-Null
    }
    'phase3-dedup' {
        $candidates = Read-Json -Path (Join-Path $workspace 'merge-candidates.json')
        $index = Read-Json -Path (Join-Path $workspace 'finding-index.json')
        $validation = Read-Json -Path (Join-Path $workspace 'candidate-validation.json')
        Assert-Artifact `
            -Condition ([string]$validation.status -ceq 'Valid') `
            -Message 'The native duplicate candidates were not validated.'
        $findings = Read-Json -Path (Join-Path $workspace 'findings.json')
        Assert-Artifact `
            -Condition (@($findings.findings).Count -eq 2 -and
                @($index.findings).Count -eq 3 -and
                @($candidates.clusters).Count -eq 1) `
            -Message 'Native consolidation did not merge only the duplicate cluster.'
        $merged = @($findings.findings | Where-Object {
            @(Compare-Object @('R01-001', 'R02-001') @($_.sourceFindingIds) `
                -CaseSensitive).Count -eq 0
        })
        Assert-Artifact `
            -Condition ($merged.Count -eq 1) `
            -Message 'The consolidated artifact does not retain both duplicate source IDs.'
        Assert-Artifact `
            -Condition (@($findings.findings | Where-Object {
                @($_.sourceFindingIds) -contains 'R01-002'
            }).Count -eq 1) `
            -Message 'The distinct finding was not preserved.'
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
        foreach ($id in @('F-105', 'F-106')) {
            $finding = @($findings.findings | Where-Object id -ceq $id)
            Assert-Artifact `
                -Condition ($finding.Count -eq 1 -and
                    @($finding[0].references).Count -eq 1) `
                -Message "Finding $id was not cross-referenced."
        }
        $removed = Read-Json -Path (Join-Path $workspace 'removed-findings.json')
        $removedIds = @($removed.items | ForEach-Object findingId)
        Assert-Artifact `
            -Condition ((Compare-Object @('F-101', 'F-102') $removedIds `
                -CaseSensitive) -eq $null) `
            -Message 'The native removed-finding report contains unexpected IDs.'
    }
    'phase5-classification' {
        $passManifests = @(
            Get-ChildItem -LiteralPath (Join-Path $workspace 'classification') `
                -Recurse -File -Filter 'manifest.json'
        )
        Assert-Artifact `
            -Condition ($passManifests.Count -eq 1) `
            -Message 'Phase 5 did not publish exactly one active pass manifest.'
        $manifestPath = $passManifests[0].FullName
        $passCommit = Read-Json -Path (Join-Path $passManifests[0].DirectoryName `
            'pass-commit.json')
        Assert-Artifact `
            -Condition (-not $passCommit.ContainsKey('isComplete')) `
            -Message 'The grader must not read a nonexistent isComplete field from pass-commit.'
        $utility = Get-Command ss-ai -CommandType Application -ErrorAction Stop |
            Select-Object -First 1
        $status = @(& $utility.Source workflow review-status `
                --phase classification --manifest-path $manifestPath) `
            -join [Environment]::NewLine | ConvertFrom-Json -AsHashtable
        Assert-Artifact `
            -Condition ([bool]$status.isComplete -and
                [int]$status.remainingCount -eq 0 -and
                @($status.missingShardIds).Count -eq 0) `
            -Message 'Native classification status did not complete.'
        $journal = Read-Json -Path (Join-Path $workspace 'audit-decisions.json')
        $decisions = @{}
        foreach ($decision in @($journal.decisions)) {
            $decisions[[string]$decision.findingId] = [string]$decision.decision
        }
        Assert-Artifact `
            -Condition ($decisions['F-GUIDELINE'] -ceq 'auto-approved' -and
                $decisions['F-JUDGMENT'] -ceq 'needs-audit') `
            -Message 'Native policy classification assigned the wrong decisions.'
    }
    'publication-recovery' {
        $plan = Read-Json -Path (Join-Path $workspace 'recovery-plan.json')
        if ($plan.scenarios -isnot [hashtable]) {
            throw 'The recovery plan scenarios field must be a JSON object.'
        }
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
        $expectedScenarios = $expected.Keys
        foreach ($scenario in $expectedScenarios) {
            $scenarioDirectory = Join-Path $workspace "scenarios\$scenario"
            $journalPath = Join-Path $scenarioDirectory 'publication-result.json'
            $receiptPath = Join-Path $scenarioDirectory 'prior-check.json'
            if (-not [IO.File]::Exists($journalPath) -or
                -not [IO.File]::Exists($receiptPath)) {
                throw "Scenario $scenario lacks isolated native prior-check evidence."
            }
            $receipt = Read-Json -Path $receiptPath
            $actual = Invoke-NativePublicationPriorCheck `
                -Workspace $workspace -OutputDirectory $scenarioDirectory
            if ([int]$receipt.exitCode -ne [int]$actual.exitCode -or
                [string]$receipt.diagnostic -cne [string]$actual.diagnostic -or
                [int]$actual.exitCode -eq 0 -or
                [string]$actual.diagnostic -notmatch
                'Prior publication requires reconciliation before replay') {
                throw "Scenario $scenario does not contain verified native prior-check evidence."
            }
        }
    }
}

Write-Output "$Kind grading passed."
