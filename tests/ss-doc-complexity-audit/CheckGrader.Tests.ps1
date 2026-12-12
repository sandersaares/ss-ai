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

    # Creates an OS-managed workspace so tests never mutate either eval fixtures
    # or findings produced by another test.
    function New-CheckWorkspace {
        [CmdletBinding(PositionalBinding = $false)]
        param(
            [Parameter(Mandatory)] [string] $CheckId,
            [Parameter(Mandatory)] [ValidateSet('pass', 'fail')] [string] $Outcome
        )

        $path = Join-Path ([IO.Path]::GetTempPath()) `
            ('ss-doc-audit-check-' + [Guid]::NewGuid().ToString('N'))
        $null = New-Item -ItemType Directory -Path $path
        $script:Workspaces.Add($path)
        $fixture = if ($Outcome -eq 'pass') {
            'golden-master'
        } else {
            "faults\$CheckId"
        }
        Copy-Item -LiteralPath (Join-Path $script:Repository `
            "evals\ss-doc-complexity-audit\fixtures\checks\$fixture\document.md") `
            -Destination (Join-Path $path 'document.md')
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
            [bool] $Reverse = $false
        )

        $documentPath = Join-Path $Workspace 'document.md'
        $check = @($script:Manifest.checks | Where-Object {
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
        }
        if ([string]$check.axis -eq 'terminology') {
            $finding.canonicalTerm = 'Source'
        }
        if ($CheckId -eq 'lossless-bloat') {
            $finding.proposedRewrite = 'Readiness is a progress hint; callers perform the operation to learn its result.'
            $finding.preservedClaims = @($check.expectedPreservedClaims)
        }
        return [pscustomobject]$finding
    }

    # Writes one eval receipt into its isolated workspace.
    function Write-Findings {
        [CmdletBinding(PositionalBinding = $false)]
        param(
            [Parameter(Mandatory)] [string] $Workspace,
            [Parameter(Mandatory)] [string] $CheckId,
            [Parameter(Mandatory)] [string] $Verdict,
            [Parameter(Mandatory)] [AllowEmptyCollection()] [object[]] $Findings,
            [string[]] $ChecksRun = @($CheckId)
        )

        [ordered]@{
            schemaVersion = 1
            semanticReviewCompleted = $true
            verdict = $Verdict
            checksRun = $ChecksRun
            findings = $Findings
        } | ConvertTo-Json -Depth 20 |
            Set-Content -LiteralPath (Join-Path $Workspace 'findings.json') `
                -Encoding utf8NoBOM
    }

    # Runs the production grader and preserves its exit code and diagnostics.
    function Invoke-CheckGrader {
        [CmdletBinding(PositionalBinding = $false)]
        param(
            [Parameter(Mandatory)] [string] $Workspace,
            [Parameter(Mandatory)] [string] $CheckId,
            [Parameter(Mandatory)] [ValidateSet('pass', 'fail')] [string] $Outcome
        )

        $previousNativePreference = $PSNativeCommandUseErrorActionPreference
        try {
            $PSNativeCommandUseErrorActionPreference = $false
            $output = & pwsh -NoProfile -NonInteractive -File $script:Grader `
                -WorkspacePath $Workspace -ManifestPath $script:ManifestPath `
                -CheckId $CheckId -ExpectedOutcome $Outcome 2>&1 | Out-String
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
        $finding = New-Finding -Workspace $workspace -CheckId factual-contradiction
        Write-Findings -Workspace $workspace -CheckId factual-contradiction `
            -Verdict targeted-edits-needed -Findings @($finding)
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
            schemaVersion = 1
            semanticReviewCompleted = $true
            verdict = 'no-material-issue-found'
            checksRun = 'factual-contradiction'
            findings = @()
        }
        $payload | ConvertTo-Json -Depth 20 |
            Set-Content -LiteralPath (Join-Path $workspace 'findings.json') `
                -Encoding utf8NoBOM

        (Invoke-CheckGrader -Workspace $workspace `
            -CheckId factual-contradiction -Outcome pass).ExitCode |
            Should -Not -Be 0
    }

    It 'rejects non-boolean semanticReviewCompleted values' {
        $workspace = New-CheckWorkspace -CheckId factual-contradiction -Outcome pass
        $payload = [ordered]@{
            schemaVersion = 1
            semanticReviewCompleted = 'false'
            verdict = 'no-material-issue-found'
            checksRun = @('factual-contradiction')
            findings = @()
        }
        $payload | ConvertTo-Json -Depth 20 |
            Set-Content -LiteralPath (Join-Path $workspace 'findings.json') `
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

    It 'requires a strictly shorter bloat rewrite and nonblank preserved claims' {
        $workspace = New-CheckWorkspace -CheckId lossless-bloat -Outcome fail
        $finding = New-Finding -Workspace $workspace -CheckId lossless-bloat
        $finding.proposedRewrite = $finding.evidence.quote
        Write-Findings -Workspace $workspace -CheckId lossless-bloat `
            -Verdict targeted-edits-needed -Findings @($finding)
        (Invoke-CheckGrader -Workspace $workspace `
            -CheckId lossless-bloat -Outcome fail).ExitCode |
            Should -Not -Be 0

        $workspace = New-CheckWorkspace -CheckId lossless-bloat -Outcome fail
        $finding = New-Finding -Workspace $workspace -CheckId lossless-bloat
        $finding.preservedClaims = @($finding.preservedClaims, '   ')
        Write-Findings -Workspace $workspace -CheckId lossless-bloat `
            -Verdict targeted-edits-needed -Findings @($finding)
        (Invoke-CheckGrader -Workspace $workspace `
            -CheckId lossless-bloat -Outcome fail).ExitCode |
            Should -Not -Be 0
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
            -StartLine 61 -EndLine 61 -StartColumn 1 -EndColumn 43
        Write-Findings -Workspace $workspace -CheckId stilted-terminology `
            -Verdict targeted-edits-needed -Findings @($finding)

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
            $documentPath = Join-Path $script:Repository (
                "evals\ss-doc-complexity-audit\fixtures\checks\faults\$($check.checkId)\document.md"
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

    It 'keeps every fault fixture to one small isolated diff hunk' {
        $goldenPath = Join-Path $script:Repository `
            'evals\ss-doc-complexity-audit\fixtures\checks\golden-master\document.md'
        foreach ($check in @($script:Manifest.checks)) {
            $faultPath = Join-Path $script:Repository (
                "evals\ss-doc-complexity-audit\fixtures\checks\faults\$($check.checkId)\document.md"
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
            @($diff | Where-Object { $_ -match '^@@ ' }).Count | Should -Be 1
            @($diff | Where-Object { $_ -match '^[+-][^+-]' }).Count |
                Should -BeLessOrEqual 8
        }
    }
}
