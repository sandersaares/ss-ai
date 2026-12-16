#Requires -Version 7.6

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $true

BeforeAll {
    $script:Repository = Split-Path -Parent (Split-Path -Parent $PSScriptRoot)
    $script:Grader = Join-Path $script:Repository `
        'dev\ss-doc-complexity-audit\evals\Test-DocAuditCheck.ps1'
    $script:ManifestPath = Join-Path $script:Repository `
        'evals\ss-doc-complexity-audit\fixtures\checks\manifest.json'
    $script:Manifest = Get-Content -LiteralPath $script:ManifestPath -Raw |
        ConvertFrom-Json -NoEnumerate
    $script:Workspaces = [Collections.Generic.List[string]]::new()
    $script:SsAi = Join-Path $script:Repository 'target\debug\ss-ai.exe'
    if (-not (Test-Path -LiteralPath $script:SsAi -PathType Leaf)) {
        $script:SsAi = (Get-Command ss-ai -CommandType Application -ErrorAction Stop |
            Select-Object -First 1).Source
    }

    # Creates an OS-managed workspace so tests never mutate either eval fixtures
    # or findings produced by another test.
    function New-CheckWorkspace {
        [CmdletBinding(PositionalBinding = $false)]
        param(
            [Parameter(Mandatory)] [string] $CheckId,
            [Parameter(Mandatory)] [ValidateSet('pass', 'fail')] [string] $Outcome,
            [string] $CaseId
        )

        $path = Join-Path ([IO.Path]::GetTempPath()) `
            ('ss-doc-audit-check-' + [Guid]::NewGuid().ToString('N'))
        $null = New-Item -ItemType Directory -Path $path
        $script:Workspaces.Add($path)
        $fixture = if ($Outcome -eq 'pass') {
            'golden-master'
        } elseif ([string]::IsNullOrWhiteSpace($CaseId)) {
            "faults\$CheckId"
        } else {
            "faults\$CaseId"
        }
        Copy-Item -LiteralPath (Join-Path $script:Repository `
            "evals\ss-doc-complexity-audit\fixtures\checks\$fixture\document.md") `
            -Destination (Join-Path $path 'document.md')
        $null = New-Item -ItemType Directory -Path (Join-Path $path 'audit-state')
        '# Documentation audit report' |
            Set-Content -LiteralPath (Join-Path $path 'report.md')
        return $path
    }

    # Returns an exact inclusive range for constructing contract-conforming test
    # evidence without relying on hand-maintained quotation text.
    function Get-ExactSpan {
        [CmdletBinding(PositionalBinding = $false)]
        param(
            [Parameter(Mandatory)] [string] $DocumentPath,
            [Parameter(Mandatory)] [int] $StartLine,
            [Parameter(Mandatory)] [int] $EndLine,
            [Parameter(Mandatory)] [int] $StartColumn,
            [Parameter(Mandatory)] [int] $EndColumn
        )

        $lines = [IO.File]::ReadAllLines($DocumentPath)
        if ($StartLine -lt 1 -or $EndLine -lt $StartLine -or
            $EndLine -gt $lines.Count -or $StartColumn -lt 1 -or
            $EndColumn -lt 1 -or $StartColumn -gt $lines[$StartLine - 1].Length -or
            $EndColumn -gt $lines[$EndLine - 1].Length) {
            throw 'Test evidence range is out of bounds.'
        }
        $parts = [Collections.Generic.List[string]]::new()
        if ($StartLine -eq $EndLine) {
            $null = $parts.Add($lines[$StartLine - 1].Substring(
                $StartColumn - 1, $EndColumn - $StartColumn + 1))
        } else {
            $null = $parts.Add($lines[$StartLine - 1].Substring($StartColumn - 1))
            for ($index = $StartLine + 1; $index -lt $EndLine; $index++) {
                $null = $parts.Add($lines[$index - 1])
            }
            $null = $parts.Add($lines[$EndLine - 1].Substring(0, $EndColumn))
        }
        [pscustomobject]@{
            sourcePath = 'document.md'
            quote = $parts -join "`n"
            startLine = $StartLine
            endLine = $EndLine
            startColumn = $StartColumn
            endColumn = $EndColumn
        }
    }

    # Resolves one manifest anchor against the staged document.
    function Get-AnchorSpan {
        [CmdletBinding(PositionalBinding = $false)]
        param(
            [Parameter(Mandatory)] [string] $DocumentPath,
            [Parameter(Mandatory)] [psobject] $Anchor
        )

        Get-ExactSpan -DocumentPath $DocumentPath `
            -StartLine ([int]$Anchor.startLine) `
            -EndLine ([int]$Anchor.endLine) `
            -StartColumn ([int]$Anchor.startColumn) `
            -EndColumn ([int]$Anchor.endColumn)
    }

    # Builds a complete finding for one manifest case and optionally swaps the
    # primary/supporting orientation for the factual orientation test.
    function New-Finding {
        [CmdletBinding(PositionalBinding = $false)]
        param(
            [Parameter(Mandatory)] [string] $Workspace,
            [Parameter(Mandatory)] [string] $CheckId,
            [string] $CaseId,
            [bool] $Reverse = $false
        )

        $documentPath = Join-Path $Workspace 'document.md'
        $resolvedCaseId = if ([string]::IsNullOrWhiteSpace($CaseId)) {
            $CheckId
        } else {
            $CaseId
        }
        $check = @($script:Manifest.checks | Where-Object {
            $entryCaseId = if ($_.PSObject.Properties['caseId']) {
                [string]$_.caseId
            } else {
                [string]$_.checkId
            }
            $entryCaseId -ceq $resolvedCaseId -and
                [string]$_.checkId -ceq $CheckId
        })[0]
        $primary = Get-AnchorSpan -DocumentPath $documentPath `
            -Anchor $check.primaryAnchor
        $supporting = @()
        if ($check.PSObject.Properties['supportingAnchor']) {
            $supporting = @(
                Get-AnchorSpan -DocumentPath $documentPath `
                    -Anchor $check.supportingAnchor
            )
        }
        if ($check.PSObject.Properties['supportingAnchors']) {
            $supporting = @(
                foreach ($anchor in @($check.supportingAnchors)) {
                    Get-AnchorSpan -DocumentPath $documentPath -Anchor $anchor
                }
            )
        }
        if ($Reverse) {
            $primary, $supporting = $supporting[0], @($primary)
        }

        $finding = [ordered]@{
            findingId = "$CheckId-finding"
            checkId = $CheckId
            axis = [string]$check.axis
            summary = [string]$check.summary
            readerConsequence = 'A reader could make a concrete behavior or wording decision from the wrong interpretation.'
            evidence = $primary
            supportingEvidence = $supporting
            actionable = $true
            rejectionLevel = $false
            dismissed = $false
        }
        if ([string]$check.axis -eq 'terminology') {
            $finding.canonicalTerm = 'Source'
        }
        return [pscustomobject]$finding
    }

    # Writes native-shaped audit state into its isolated workspace.
    function Write-Findings {
        [CmdletBinding(PositionalBinding = $false)]
        param(
            [Parameter(Mandatory)] [string] $Workspace,
            [Parameter(Mandatory)] [string] $CheckId,
            [Parameter(Mandatory)] [string] $Verdict,
            [Parameter(Mandatory)] [AllowEmptyCollection()] [object[]] $Findings,
            [string[]] $ChecksRun = @($CheckId)
        )

        $documentPath = Join-Path $Workspace 'document.md'
        $content = Get-Content -LiteralPath $documentPath -Raw
        $contentBytes = [Text.Encoding]::UTF8.GetBytes($content)
        $contentSha256 = [Convert]::ToHexString(
            [Security.Cryptography.SHA256]::HashData($contentBytes)
        ).ToLowerInvariant()
        $lineCount = [IO.File]::ReadAllLines($documentPath).Count
        $state = [ordered]@{
            stateVersion = 3
            comparison = @{
                kind = 'files'
                baseRevision = $null
                headRevision = $null
                baseRef = $null
                headRef = $null
                repository = $null
                mergeBase = $null
            }
            readingUnits = @(@{
                sourcePath = 'document.md'
                genre = 'designDoc'
                content = $content
                contentSha256 = $contentSha256
                changedHeadLines = @(1..$lineCount)
                touchedScopes = @(@{ startLine = 1; endLine = $lineCount })
            })
            supportingSources = @()
            semanticReviewStatus = 'completed'
            checksRun = $ChecksRun
            findings = $Findings
            feedback = @()
            verdict = @{
                value = $Verdict
                rejectionRecommended = $false
                rule = if ($Verdict -eq 'targeted-edits-needed') { 4 } else { 5 }
            }
            diagnostics = @()
        }
        $state | ConvertTo-Json -Depth 20 |
            Set-Content -LiteralPath (Join-Path $Workspace 'audit-state\audit-state.json') `
                -Encoding utf8NoBOM
        $oldNative = $PSNativeCommandUseErrorActionPreference
        try {
            $PSNativeCommandUseErrorActionPreference = $false
            $renderOutput = & $script:SsAi doc-audit render-report `
                --state-directory (Join-Path $Workspace 'audit-state') `
                --output-path (Join-Path $Workspace 'report.md') 2>&1
            $renderExitCode = $LASTEXITCODE
        } finally {
            $PSNativeCommandUseErrorActionPreference = $oldNative
        }
        $null = $renderOutput
        if ($renderExitCode -eq 0) {
            $LASTEXITCODE = 0
        }
    }

    # Runs the production grader and preserves its exit code and diagnostics.
    function Invoke-CheckGrader {
        [CmdletBinding(PositionalBinding = $false)]
        param(
            [Parameter(Mandatory)] [string] $Workspace,
            [Parameter(Mandatory)] [string] $CheckId,
            [Parameter(Mandatory)] [ValidateSet('pass', 'fail')] [string] $Outcome,
            [string] $CaseId
        )

        $previousNativePreference = $PSNativeCommandUseErrorActionPreference
        try {
            $PSNativeCommandUseErrorActionPreference = $false
            $arguments = @(
                '-NoProfile'
                '-NonInteractive'
                '-File'
                $script:Grader
                '-WorkspacePath'
                $Workspace
                '-ManifestPath'
                $script:ManifestPath
                '-CheckId'
                $CheckId
                '-ExpectedOutcome'
                $Outcome
            )
            if (-not [string]::IsNullOrWhiteSpace($CaseId)) {
                $arguments += @('-CaseId', $CaseId)
            }
            $output = & pwsh @arguments 2>&1 | Out-String
            $exitCode = $LASTEXITCODE
        } finally {
            $PSNativeCommandUseErrorActionPreference = $previousNativePreference
        }
        [pscustomobject]@{ ExitCode = $exitCode; Output = $output }
    }
}

Describe 'Single-check documentation audit grader' {
    AfterEach {
        foreach ($path in @($script:Workspaces)) {
            if (Test-Path -LiteralPath $path) {
                Remove-Item -LiteralPath $path -Recurse -Force
            }
        }
        $script:Workspaces.Clear()
    }

    It 'accepts a clean result with zero findings and one matching check' {
        $workspace = New-CheckWorkspace -CheckId factual-contradiction -Outcome pass
        Write-Findings -Workspace $workspace -CheckId factual-contradiction `
            -Verdict no-material-issue-found -Findings @()

        $result = Invoke-CheckGrader -Workspace $workspace `
            -CheckId factual-contradiction -Outcome pass

        $result.ExitCode | Should -Be 0
    }

    It 'rejects a clean result with the wrong checksRun or an extra finding' {
        foreach ($checksRun in @(@('term-overloading'), @('factual-contradiction', 'extra'))) {
            $workspace = New-CheckWorkspace -CheckId factual-contradiction -Outcome pass
            Write-Findings -Workspace $workspace -CheckId factual-contradiction `
                -Verdict no-material-issue-found -Findings @() -ChecksRun $checksRun
            (Invoke-CheckGrader -Workspace $workspace `
                -CheckId factual-contradiction -Outcome pass).ExitCode |
                Should -Not -Be 0
        }

        $workspace = New-CheckWorkspace -CheckId factual-contradiction -Outcome pass
        # A clean baseline need not contain text at the fault anchor, so construct
        # a valid in-document finding from an unrelated span for this pass case.
        $finding = [pscustomobject][ordered]@{
            findingId = 'factual-contradiction-finding'
            checkId = 'factual-contradiction'
            axis = 'accuracy'
            summary = 'An extra finding makes a clean result invalid.'
            readerConsequence = 'A reader could trust an issue that the pass contract excludes.'
            evidence = Get-ExactSpan `
                -DocumentPath (Join-Path $workspace 'document.md') `
                -StartLine 1 -EndLine 1 -StartColumn 1 -EndColumn 1
            actionable = $true
            rejectionLevel = $false
            dismissed = $false
        }
        Write-Findings -Workspace $workspace -CheckId factual-contradiction `
            -Verdict no-material-issue-found -Findings @($finding)
        (Invoke-CheckGrader -Workspace $workspace `
            -CheckId factual-contradiction -Outcome pass).ExitCode |
            Should -Not -Be 0
    }

    It 'accepts exact primary and supporting evidence' {
        $workspace = New-CheckWorkspace -CheckId term-overloading -Outcome fail
        $finding = New-Finding -Workspace $workspace -CheckId term-overloading
        Write-Findings -Workspace $workspace -CheckId term-overloading `
            -Verdict targeted-edits-needed -Findings @($finding)

        $result = Invoke-CheckGrader -Workspace $workspace `
            -CheckId term-overloading -Outcome fail

        $result.ExitCode | Should -Be 0
    }

    It 'rejects scalar checksRun values' {
        $workspace = New-CheckWorkspace -CheckId factual-contradiction -Outcome pass
        $payload = [ordered]@{
            stateVersion = 3
            semanticReviewStatus = 'completed'
            verdict = @{ value = 'no-material-issue-found' }
            checksRun = 'factual-contradiction'
            findings = @()
        }
        $payload | ConvertTo-Json -Depth 20 |
            Set-Content -LiteralPath (Join-Path $workspace 'audit-state\audit-state.json') `
                -Encoding utf8NoBOM

        (Invoke-CheckGrader -Workspace $workspace `
            -CheckId factual-contradiction -Outcome pass).ExitCode |
            Should -Not -Be 0
    }

    It 'rejects non-string semanticReviewStatus values' {
        $workspace = New-CheckWorkspace -CheckId factual-contradiction -Outcome pass
        $payload = [ordered]@{
            stateVersion = 3
            semanticReviewStatus = $false
            verdict = @{ value = 'no-material-issue-found' }
            checksRun = @('factual-contradiction')
            findings = @()
        }
        $payload | ConvertTo-Json -Depth 20 |
            Set-Content -LiteralPath (Join-Path $workspace 'audit-state\audit-state.json') `
                -Encoding utf8NoBOM

        (Invoke-CheckGrader -Workspace $workspace `
            -CheckId factual-contradiction -Outcome pass).ExitCode |
            Should -Not -Be 0
    }

    It 'rejects verdicts outside the native finding enum' {
        $workspace = New-CheckWorkspace -CheckId term-overloading -Outcome fail
        $finding = New-Finding -Workspace $workspace -CheckId term-overloading
        Write-Findings -Workspace $workspace -CheckId term-overloading `
            -Verdict rewrite-recommended -Findings @($finding)

        (Invoke-CheckGrader -Workspace $workspace `
            -CheckId term-overloading -Outcome fail).ExitCode |
            Should -Not -Be 0
    }

    It 'rejects the automated rejection verdict' {
        $workspace = New-CheckWorkspace -CheckId term-overloading -Outcome fail
        $finding = New-Finding -Workspace $workspace -CheckId term-overloading
        Write-Findings -Workspace $workspace -CheckId term-overloading `
            -Verdict reject-not-understandable-enough -Findings @($finding)

        (Invoke-CheckGrader -Workspace $workspace `
            -CheckId term-overloading -Outcome fail).ExitCode |
            Should -Not -Be 0
    }

    It 'rejects human-confirmed rejection in a finding' {
        $workspace = New-CheckWorkspace -CheckId term-overloading -Outcome fail
        $finding = New-Finding -Workspace $workspace -CheckId term-overloading
        $finding | Add-Member -NotePropertyName humanConfirmedRejection `
            -NotePropertyValue @{
                findingId = $finding.findingId
                readerConsequence = $finding.readerConsequence
                rationale = 'Automated fixture must reject this field.'
            }
        Write-Findings -Workspace $workspace -CheckId term-overloading `
            -Verdict targeted-edits-needed -Findings @($finding)

        (Invoke-CheckGrader -Workspace $workspace `
            -CheckId term-overloading -Outcome fail).ExitCode |
            Should -Not -Be 0
    }

    It 'normalizes an absolute in-workspace document path' {
        $workspace = New-CheckWorkspace -CheckId term-overloading -Outcome fail
        $finding = New-Finding -Workspace $workspace -CheckId term-overloading
        $finding.evidence.sourcePath = Join-Path $workspace 'document.md'
        Write-Findings -Workspace $workspace -CheckId term-overloading `
            -Verdict targeted-edits-needed -Findings @($finding)

        $result = Invoke-CheckGrader -Workspace $workspace `
            -CheckId term-overloading -Outcome fail
        $result.ExitCode | Should -Be 0 -Because $result.Output
    }

    It 'rejects supporting evidence that duplicates the primary span' {
        $workspace = New-CheckWorkspace -CheckId term-overloading -Outcome fail
        $finding = New-Finding -Workspace $workspace -CheckId term-overloading
        $finding.supportingEvidence = @($finding.evidence)
        Write-Findings -Workspace $workspace -CheckId term-overloading `
            -Verdict targeted-edits-needed -Findings @($finding)

        (Invoke-CheckGrader -Workspace $workspace `
            -CheckId term-overloading -Outcome fail).ExitCode |
            Should -Not -Be 0
    }

    It 'rejects wrong check and axis identity' {
        foreach ($field in @('checkId', 'axis')) {
            $workspace = New-CheckWorkspace -CheckId stilted-terminology -Outcome fail
            $finding = New-Finding -Workspace $workspace `
                -CheckId stilted-terminology
            $finding.$field = 'wrong'
            Write-Findings -Workspace $workspace -CheckId stilted-terminology `
                -Verdict targeted-edits-needed -Findings @($finding)
            (Invoke-CheckGrader -Workspace $workspace `
                -CheckId stilted-terminology -Outcome fail).ExitCode |
                Should -Not -Be 0
        }
    }

    It 'rejects a valid same-line quote that only misses the anchor column' {
        $workspace = New-CheckWorkspace -CheckId stilted-terminology -Outcome fail
        $finding = New-Finding -Workspace $workspace -CheckId stilted-terminology
        $finding.evidence = Get-ExactSpan `
            -DocumentPath (Join-Path $workspace 'document.md') `
            -StartLine 41 -EndLine 41 -StartColumn 1 -EndColumn 23
        Write-Findings -Workspace $workspace -CheckId stilted-terminology `
            -Verdict targeted-edits-needed -Findings @($finding)

        (Invoke-CheckGrader -Workspace $workspace `
            -CheckId stilted-terminology -Outcome fail).ExitCode |
            Should -Not -Be 0
    }

    It 'selects a distinct fault variant by case ID for the same check ID' {
        $workspace = New-CheckWorkspace -CheckId stilted-terminology `
            -CaseId stilted-terminology-attachment -Outcome fail
        $finding = New-Finding -Workspace $workspace `
            -CheckId stilted-terminology `
            -CaseId stilted-terminology-attachment
        Write-Findings -Workspace $workspace -CheckId stilted-terminology `
            -Verdict targeted-edits-needed -Findings @($finding)

        (Invoke-CheckGrader -Workspace $workspace `
            -CheckId stilted-terminology `
            -CaseId stilted-terminology-attachment -Outcome fail).ExitCode |
            Should -Be 0
        (Invoke-CheckGrader -Workspace $workspace `
            -CheckId stilted-terminology -Outcome fail).ExitCode |
            Should -Not -Be 0
    }

    It 'rejects missing supporting evidence and extra unrelated findings' {
        $workspace = New-CheckWorkspace -CheckId term-overloading -Outcome fail
        $finding = New-Finding -Workspace $workspace -CheckId term-overloading
        $finding.supportingEvidence = @()
        Write-Findings -Workspace $workspace -CheckId term-overloading `
            -Verdict targeted-edits-needed -Findings @($finding)
        (Invoke-CheckGrader -Workspace $workspace `
            -CheckId term-overloading -Outcome fail).ExitCode |
            Should -Not -Be 0

        $workspace = New-CheckWorkspace -CheckId term-overloading -Outcome fail
        $finding = New-Finding -Workspace $workspace -CheckId term-overloading
        Write-Findings -Workspace $workspace -CheckId term-overloading `
            -Verdict targeted-edits-needed -Findings @($finding, $finding)
        (Invoke-CheckGrader -Workspace $workspace `
            -CheckId term-overloading -Outcome fail).ExitCode |
            Should -Not -Be 0
    }

    It 'permits reversed factual anchors but rejects reversed oriented anchors' {
        $workspace = New-CheckWorkspace -CheckId factual-contradiction -Outcome fail
        $finding = New-Finding -Workspace $workspace `
            -CheckId factual-contradiction -Reverse $true
        Write-Findings -Workspace $workspace -CheckId factual-contradiction `
            -Verdict targeted-edits-needed -Findings @($finding)
        (Invoke-CheckGrader -Workspace $workspace `
            -CheckId factual-contradiction -Outcome fail).ExitCode |
            Should -Be 0

        $workspace = New-CheckWorkspace -CheckId term-overloading -Outcome fail
        $finding = New-Finding -Workspace $workspace `
            -CheckId term-overloading -Reverse $true
        Write-Findings -Workspace $workspace -CheckId term-overloading `
            -Verdict targeted-edits-needed -Findings @($finding)
        (Invoke-CheckGrader -Workspace $workspace `
            -CheckId term-overloading -Outcome fail).ExitCode |
            Should -Not -Be 0
    }
}

Describe 'Check fixture manifest' {
    It 'keeps all task graders bound to the committed manifest' {
        $taskRoot = Join-Path $script:Repository `
            'evals\ss-doc-complexity-audit\tasks\checks'
        $tasks = @(Get-ChildItem -LiteralPath $taskRoot -Filter '*.yaml' -File)
        $tasks.Count | Should -Be 18
        foreach ($task in $tasks) {
            $content = Get-Content -LiteralPath $task.FullName -Raw
            $content | Should -Match `
                '(?m)^        - evals/ss-doc-complexity-audit/fixtures/checks/manifest\.json$'
            $content | Should -Not -Match '\.waza-cache/.*/manifest\.json'
        }
    }

    It 'resolves every primary and supporting anchor to a valid fault-fixture span' {
        foreach ($check in @($script:Manifest.checks)) {
            $caseId = if ($check.PSObject.Properties['caseId']) {
                [string]$check.caseId
            } else {
                [string]$check.checkId
            }
            $documentPath = Join-Path $script:Repository (
                "evals\ss-doc-complexity-audit\fixtures\checks\faults\$caseId\document.md"
            )
            { Get-AnchorSpan -DocumentPath $documentPath -Anchor $check.primaryAnchor } |
                Should -Not -Throw
            if ($check.PSObject.Properties['supportingAnchor']) {
                { Get-AnchorSpan -DocumentPath $documentPath -Anchor $check.supportingAnchor } |
                    Should -Not -Throw
            }
            if ($check.PSObject.Properties['supportingAnchors']) {
                foreach ($anchor in @($check.supportingAnchors)) {
                    { Get-AnchorSpan -DocumentPath $documentPath -Anchor $anchor } |
                        Should -Not -Throw
                }
            }
        }
    }

    It 'uses distinct option and telemetry anchors for an unqualified provider' {
        $check = @($script:Manifest.checks | Where-Object {
            $_.checkId -eq 'unqualified-generic-term'
        })[0]
        @($check.supportingAnchors).Count | Should -Be 2
        $check.requireAllSupportingAnchors | Should -BeTrue

        foreach ($anchor in @($check.supportingAnchors)) {
            ($anchor.startLine -eq $check.primaryAnchor.startLine -and
                $anchor.endLine -eq $check.primaryAnchor.endLine -and
                $anchor.startColumn -eq $check.primaryAnchor.startColumn -and
                $anchor.endColumn -eq $check.primaryAnchor.endColumn) |
                Should -BeFalse
        }

        $workspace = New-CheckWorkspace `
            -CheckId unqualified-generic-term -Outcome fail
        $finding = New-Finding -Workspace $workspace `
            -CheckId unqualified-generic-term
        Write-Findings -Workspace $workspace `
            -CheckId unqualified-generic-term `
            -Verdict targeted-edits-needed -Findings @($finding)
        (Invoke-CheckGrader -Workspace $workspace `
            -CheckId unqualified-generic-term -Outcome fail).ExitCode |
            Should -Be 0
    }

    It 'keeps every fault fixture to small isolated diff hunks' {
        $goldenPath = Join-Path $script:Repository `
            'evals\ss-doc-complexity-audit\fixtures\checks\golden-master\document.md'
        foreach ($check in @($script:Manifest.checks)) {
            $caseId = if ($check.PSObject.Properties['caseId']) {
                [string]$check.caseId
            } else {
                [string]$check.checkId
            }
            $faultPath = Join-Path $script:Repository (
                "evals\ss-doc-complexity-audit\fixtures\checks\faults\$caseId\document.md"
            )
            $previousNativePreference = $PSNativeCommandUseErrorActionPreference
            try {
                $PSNativeCommandUseErrorActionPreference = $false
                $diff = @(& git --no-pager diff --no-index --unified=0 `
                    $goldenPath $faultPath)
                $exitCode = $LASTEXITCODE
            } finally {
                $PSNativeCommandUseErrorActionPreference = $previousNativePreference
            }
            $exitCode | Should -Be 1
            $expectedHunkCount = if ($caseId -eq 'unqualified-generic-term-sparse') {
                3
            } else {
                1
            }
            @($diff | Where-Object { $_ -match '^@@ ' }).Count |
                Should -Be $expectedHunkCount
            @($diff | Where-Object { $_ -match '^[+-][^+-]' }).Count |
                Should -BeLessOrEqual 8
        }
    }
}
