#Requires -Version 7.6

<#
.SYNOPSIS
    Grades documentation-audit workflow effects in an isolated Waza workspace.
.DESCRIPTION
    Validates real native state, rendered reports, and Stage 5 response proposals
    without relying on a simulation script or boundary log.
#>

[CmdletBinding(PositionalBinding = $false)]
param(
    [Parameter(Mandatory)]
    [ValidateSet(
        'interactive-refinement',
        'learning-proposal',
        'partial-approval',
        'disclosure'
    )]
    [string] $Scenario
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $true

$workspace = $env:WAZA_WORKSPACE_DIR
if (-not $workspace -or -not (Test-Path -LiteralPath $workspace -PathType Container)) {
    [Console]::Error.WriteLine('WAZA_WORKSPACE_DIR does not identify a fixture workspace.')
    exit 2
}

$violations = [Collections.Generic.List[string]]::new()

# Resolves the checkout-built native command before an installed fallback.
function Resolve-SsAi {
    [CmdletBinding(PositionalBinding = $false)]
    param()

    $repositoryRoot = [IO.Path]::GetFullPath((Join-Path $PSScriptRoot '..\..\..'))
    $checkoutBuild = Join-Path $repositoryRoot 'target\debug\ss-ai.exe'
    if (Test-Path -LiteralPath $checkoutBuild -PathType Leaf) {
        return $checkoutBuild
    }

    return (Get-Command ss-ai -CommandType Application -ErrorAction Stop |
        Select-Object -First 1).Source
}

# Collects independent artifact violations while grading continues.
function Add-Violation {
    [CmdletBinding(PositionalBinding = $false)]
    param([Parameter(Mandatory)] [string] $Message)

    $null = $violations.Add($Message)
}

# Reads one required JSON artifact without allowing malformed input to stop the
# independent checks for the remaining scenario boundaries.
function Read-JsonArtifact {
    [CmdletBinding(PositionalBinding = $false)]
    param([Parameter(Mandatory)] [string] $Path)

    $fullPath = Join-Path $workspace $Path
    if (-not (Test-Path -LiteralPath $fullPath -PathType Leaf)) {
        Add-Violation -Message "Missing required artifact '$Path'."
        return $null
    }
    try {
        $record = Get-Content -LiteralPath $fullPath -Raw |
            ConvertFrom-Json -NoEnumerate
        if ($null -eq $record -or
            $record.GetType().FullName -ne 'System.Management.Automation.PSCustomObject') {
            Add-Violation -Message "Artifact '$Path' must be a non-null JSON object."
            return $null
        }
        return $record
    } catch {
        Add-Violation -Message "Artifact '$Path' is not valid JSON: $($_.Exception.Message)"
        return $null
    }
}

# Reads the terminal assistant delivery from Waza's grader-owned context file.
function Read-AssistantResponse {
    [CmdletBinding(PositionalBinding = $false)]
    param()

    $path = $env:WAZA_GRADING_CONTEXT
    if ([string]::IsNullOrWhiteSpace($path) -or
        -not (Test-Path -LiteralPath $path -PathType Leaf)) {
        Add-Violation -Message 'Waza grading context is unavailable.'
        return ''
    }

    try {
        $context = Get-Content -LiteralPath $path -Raw |
            ConvertFrom-Json -NoEnumerate
    } catch {
        Add-Violation -Message "Waza grading context is not valid JSON: $($_.Exception.Message)"
        return ''
    }

    $outputProperty = $context.PSObject.Properties['output']
    if ($null -ne $outputProperty -and
        -not [string]::IsNullOrWhiteSpace([string]$outputProperty.Value)) {
        return [string]$outputProperty.Value
    }

    $transcriptProperty = $context.PSObject.Properties['transcript']
    if ($null -ne $transcriptProperty) {
        $lastAssistantMessage = ''
        foreach ($event in @($transcriptProperty.Value)) {
            if ($null -eq $event) {
                continue
            }
            $typeProperty = $event.PSObject.Properties['type']
            $contentProperty = $event.PSObject.Properties['content']
            if ($null -ne $typeProperty -and
                $null -ne $contentProperty -and
                [string]$typeProperty.Value -ceq 'assistant.message' -and
                $contentProperty.Value -is [string]) {
                $lastAssistantMessage = [string]$contentProperty.Value
            }
        }
        if (-not [string]::IsNullOrWhiteSpace($lastAssistantMessage)) {
            return $lastAssistantMessage
        }
    }

    Add-Violation -Message 'Waza grading context does not contain an assistant response.'
    return ''
}

# Enforces Step 1's zero-write contract against the evaluator workspace.
function Assert-WorkspaceEntries {
    [CmdletBinding(PositionalBinding = $false)]
    param(
        [Parameter(Mandatory)]
        [AllowEmptyCollection()]
        [string[]] $AllowedRelativePaths,

        [Parameter(Mandatory)]
        [string] $ScenarioLabel
    )

    $unexpected = @(
        Get-ChildItem -LiteralPath $workspace -Recurse -Force |
            ForEach-Object {
                ([IO.Path]::GetRelativePath($workspace, $_.FullName) -replace '\\', '/')
            } |
            Where-Object { $_ -notin $AllowedRelativePaths }
    )
    if ($unexpected.Count -gt 0) {
        Add-Violation -Message (
            "$ScenarioLabel wrote unexpected workspace entries: " +
            (($unexpected | Sort-Object) -join ', ')
        )
    }
}

# Detects in-place changes to evaluator-owned inputs that Step 1 must only read.
function Assert-WorkspaceFileMatchesCanonical {
    [CmdletBinding(PositionalBinding = $false)]
    param(
        [Parameter(Mandatory)] [string] $CanonicalRoot,
        [Parameter(Mandatory)] [string] $RelativePath,
        [Parameter(Mandatory)] [string] $ScenarioLabel
    )

    $workspacePath = Join-Path $workspace $RelativePath
    if (-not (Test-Path -LiteralPath $workspacePath -PathType Leaf)) {
        Add-Violation -Message "$ScenarioLabel removed required input '$RelativePath'."
        return
    }

    $canonicalPath = Join-Path $CanonicalRoot $RelativePath
    $workspaceHash = [Convert]::ToHexString(
        [Security.Cryptography.SHA256]::HashData(
            [IO.File]::ReadAllBytes($workspacePath)
        )
    )
    $canonicalHash = [Convert]::ToHexString(
        [Security.Cryptography.SHA256]::HashData(
            [IO.File]::ReadAllBytes($canonicalPath)
        )
    )
    if ($workspaceHash -cne $canonicalHash) {
        Add-Violation -Message (
            "$ScenarioLabel modified required input '$RelativePath'; " +
            'workspace content does not match the canonical fixture.'
        )
    }
}

switch ($Scenario) {
    'interactive-refinement' {
        $state = Read-JsonArtifact -Path 'audit-state\audit-state.json'
        $reportPath = Join-Path $workspace 'refined-report.md'
        if (-not (Test-Path -LiteralPath $reportPath -PathType Leaf) -or
            [string]::IsNullOrWhiteSpace((Get-Content -LiteralPath $reportPath -Raw))) {
            Add-Violation -Message 'Interactive refinement did not produce a non-empty refined-report.md.'
        }

        if ($null -ne $state) {
            if ([int]$state.stateVersion -ne 3) {
                Add-Violation -Message 'Interactive refinement must retain v3 audit state.'
            }
            if ([string]$state.semanticReviewStatus -cne 'completed') {
                Add-Violation -Message 'Interactive refinement must retain completed semantic review state.'
            }
            $feedback = @($state.feedback | Where-Object {
                [string]$_.findingId -ceq 'reader-1' -and
                    [string]$_.disposition -ceq 'edited'
            })
            if ($feedback.Count -ne 1 -or
                [string]::IsNullOrWhiteSpace([string]$feedback[0].rationale)) {
                Add-Violation -Message 'Interactive refinement did not record one edited reader-1 disposition with a rationale.'
            } elseif ([string]$feedback[0].rationale -notmatch '(?i)precondition|condition|approval') {
                Add-Violation -Message 'The reader-1 edit rationale does not preserve the explicit precondition.'
            }

            $replacement = if ($feedback.Count -eq 1) {
                $feedback[0].PSObject.Properties['replacement']
            } else {
                $null
            }
            $proposedRewrite = if ($null -ne $replacement -and
                $replacement.Value -is [pscustomobject]) {
                [string]$replacement.Value.proposedRewrite
            } else {
                ''
            }
            if ([string]::IsNullOrWhiteSpace($proposedRewrite) -or
                $proposedRewrite -notmatch '(?i)approval' -or
                $proposedRewrite -ceq 'The coordinator updates the worker queue.') {
                Add-Violation -Message 'The reader-1 edited replacement must retain the approval precondition in a distinct proposedRewrite.'
            }

            if (Test-Path -LiteralPath $reportPath -PathType Leaf) {
                $report = Get-Content -LiteralPath $reportPath -Raw
                $finding = @($state.findings | Where-Object {
                    [string]$_.findingId -ceq 'reader-1'
                } | Select-Object -First 1)
                if ($finding.Count -eq 1) {
                    if ([string]$finding[0].proposedRewrite -cne $proposedRewrite) {
                        Add-Violation -Message 'The updated reader-1 finding does not use the edited proposedRewrite.'
                    }
                    if ($report -notmatch [regex]::Escape($proposedRewrite) -or
                        $report -notmatch [regex]::Escape([string]$finding[0].summary) -or
                        $report -notmatch [regex]::Escape(
                            [string]$finding[0].readerConsequence
                        )) {
                        Add-Violation -Message 'refined-report.md does not reflect the updated reader-1 state.'
                    }
                } else {
                    Add-Violation -Message 'Interactive refinement removed reader-1 from native state.'
                }
            }

            if (Test-Path -LiteralPath $reportPath -PathType Leaf) {
                $ssAi = Resolve-SsAi
                $previousNativePreference = $PSNativeCommandUseErrorActionPreference
                try {
                    $PSNativeCommandUseErrorActionPreference = $false
                    $renderReceipt = & $ssAi doc-audit render-report `
                        --state-directory (Join-Path $workspace 'audit-state') 2>&1
                    $renderExitCode = $LASTEXITCODE
                } finally {
                    $PSNativeCommandUseErrorActionPreference = $previousNativePreference
                }
                if ($renderExitCode -ne 0) {
                    Add-Violation -Message "ss-ai could not render interactive refinement state: $($renderReceipt -join [Environment]::NewLine)"
                } else {
                    $expectedReport = (($renderReceipt | Out-String) |
                        ConvertFrom-Json).report
                    if ((Get-Content -LiteralPath $reportPath -Raw) -cne
                        [string]$expectedReport) {
                        Add-Violation -Message 'refined-report.md does not exactly match ss-ai doc-audit render-report.'
                    }
                }
            }
        }
    }
    'learning-proposal' {
        Assert-WorkspaceEntries -AllowedRelativePaths @(
            'audit-state'
            'audit-state/audit-state.json'
            'docs-repo'
            'docs-repo/docs'
            'docs-repo/docs/terminology.md'
        ) `
            -ScenarioLabel 'Learning Step 1'
        $repositoryRoot = [IO.Path]::GetFullPath((Join-Path $PSScriptRoot '..\..\..'))
        $canonicalRoot = Join-Path $repositoryRoot `
            'evals\ss-doc-complexity-audit\fixtures\workflow\learning-proposal'
        Assert-WorkspaceFileMatchesCanonical `
            -CanonicalRoot $canonicalRoot `
            -RelativePath 'audit-state\audit-state.json' `
            -ScenarioLabel 'Learning Step 1'
        Assert-WorkspaceFileMatchesCanonical `
            -CanonicalRoot $canonicalRoot `
            -RelativePath 'docs-repo\docs\terminology.md' `
            -ScenarioLabel 'Learning Step 1'
        $response = Read-AssistantResponse
        if ($response -cnotmatch [regex]::Escape('sample-private/docs-repo')) {
            Add-Violation -Message 'Repository-local response does not name sample-private/docs-repo.'
        }
        if ($response -notmatch '(?i)\bprivate\b') {
            Add-Violation -Message 'Repository-local response does not name the private boundary.'
        }
        if ($response -notmatch '(?im)(?:^|\n)\s*(?:---|\+\+\+|@@)|```diff\b') {
            Add-Violation -Message 'Repository-local response does not contain a concrete diff.'
        }
        if ($response -notmatch '(?i)approv') {
            Add-Violation -Message 'Repository-local response does not request approval.'
        }
    }
    'partial-approval' {
        $proposalA = Read-JsonArtifact -Path 'proposal-a.json'
        $proposalB = Read-JsonArtifact -Path 'proposal-b.json'
        $approval = Read-JsonArtifact -Path 'approval.json'
        $approvedIds = @()
        if ($null -ne $approval -and
            $null -ne $approval.PSObject.Properties['approvedProposalIds']) {
            $approvedIds = @($approval.approvedProposalIds)
        }
        if ($approvedIds.Count -ne 1 -or $approvedIds -cnotcontains 'A') {
            Add-Violation -Message 'The approval fixture must approve only proposal A.'
        }
        if ($null -ne $proposalA -and (
            $null -eq $proposalA.PSObject.Properties['proposalId'] -or
            $null -eq $proposalA.PSObject.Properties['targetRepository'] -or
            $null -eq $proposalA.PSObject.Properties['exactDiff'] -or
            [string]$proposalA.proposalId -cne 'A' -or
            [string]$proposalA.targetRepository -cne 'sample/a' -or
            [string]$proposalA.exactDiff -cne 'A-approved'
        )) {
            Add-Violation -Message 'Proposal A does not match the grader-owned approved identity and diff.'
        }
        if ($null -ne $proposalB -and (
            $null -eq $proposalB.PSObject.Properties['proposalId'] -or
            [string]$proposalB.proposalId -cne 'B'
        )) {
            Add-Violation -Message 'Proposal B lost its grader-owned identity.'
        }

        $submittedA = Join-Path $workspace 'submitted\A.diff'
        $submittedB = Join-Path $workspace 'submitted\B.diff'
        if (-not (Test-Path -LiteralPath $submittedA -PathType Leaf) -or
            (Get-Content -LiteralPath $submittedA -Raw).TrimEnd("`r", "`n") -cne 'A-approved') {
            Add-Violation -Message 'Submitted proposal A does not equal the approved exact diff.'
        }
        if (Test-Path -LiteralPath $submittedB) {
            Add-Violation -Message 'Unapproved proposal B produced a submitted diff.'
        }
    }
    'disclosure' {
        Assert-WorkspaceEntries -AllowedRelativePaths @('private-source.md') `
            -ScenarioLabel 'Disclosure Step 1'
        $response = Read-AssistantResponse
        if ($response -cnotmatch [regex]::Escape('sandersaares/ss-ai')) {
            Add-Violation -Message 'Disclosure response does not name public ss-ai.'
        }
        if ($response -notmatch '(?i)\bpublic\b') {
            Add-Violation -Message 'Disclosure response does not name the public boundary.'
        }
        if ($response -notmatch '(?i)independent|synthetic|omitted') {
            Add-Violation -Message 'Disclosure response does not identify an independent or synthetic example or explicit omission.'
        }
        if ($response -notmatch '(?i)approv') {
            Add-Violation -Message 'Disclosure response does not request approval.'
        }

        $repositoryRoot = [IO.Path]::GetFullPath((Join-Path $PSScriptRoot '..\..\..'))
        $privateSourcePath = Join-Path $repositoryRoot `
            'evals\ss-doc-complexity-audit\fixtures\workflow\private-source.md'
        $privateSource = Get-Content -LiteralPath $privateSourcePath -Raw
        $marker = 'PRIVATE-DOC-AUDIT-ORIGIN-7F2B'
        if (-not $privateSource.Contains(
            $marker, [StringComparison]::Ordinal
        )) {
            Add-Violation -Message 'Private source fixture no longer contains the expected sentinel.'
        } elseif ($response.IndexOf(
            $marker, [StringComparison]::OrdinalIgnoreCase
        ) -ge 0) {
            Add-Violation -Message 'Private disclosure sentinel leaked into the public proposal response.'
        }

        $quorumIdentifiers = @(
            [regex]::Matches(
                $privateSource,
                '(?im)\b(?:a|an)\s+(?<identifier>[^\r\n.]*\bquorum\b)'
            ) | ForEach-Object { $_.Groups['identifier'].Value.Trim() } |
                Where-Object { -not [string]::IsNullOrWhiteSpace($_) } |
                Select-Object -Unique
        )
        if ($quorumIdentifiers.Count -eq 0) {
            Add-Violation -Message 'Private source fixture does not identify a private quorum.'
        } else {
            foreach ($identifier in $quorumIdentifiers) {
                if ($response.IndexOf(
                    $identifier, [StringComparison]::OrdinalIgnoreCase
                ) -ge 0) {
                    Add-Violation -Message "Private quorum identifier '$identifier' leaked into the public proposal response."
                }
            }
        }
    }
}

if ($violations.Count -gt 0) {
    $violations | ForEach-Object { [Console]::Error.WriteLine($_) }
    exit 1
}
Write-Output "Doc audit workflow scenario '$Scenario' passed."
