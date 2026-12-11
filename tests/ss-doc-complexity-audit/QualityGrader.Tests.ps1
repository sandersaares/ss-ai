#Requires -Version 7.6

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $true

BeforeAll {
    $script:Repository = Split-Path -Parent (Split-Path -Parent $PSScriptRoot)
    $script:Grader = Join-Path $script:Repository `
        'dev\ss-doc-complexity-audit\evals\Test-DocAuditQuality.ps1'
    $script:Workspaces = [Collections.Generic.List[string]]::new()

    # Creates an isolated OS-managed quality workspace. Pester removes it in
    # AfterEach before another case can observe its receipt or grader output.
    function New-QualityWorkspace {
        [CmdletBinding(PositionalBinding = $false)]
        param()

        $path = Join-Path ([IO.Path]::GetTempPath()) `
            ('ss-doc-audit-quality-' + [Guid]::NewGuid().ToString('N'))
        $null = New-Item -ItemType Directory -Path $path
        $script:Workspaces.Add($path)
        return $path
    }

    # Runs the checked-in quality grader against synthetic receipts while
    # preserving the grader's intentional nonzero result.
    function Invoke-QualityGrader {
        [CmdletBinding(PositionalBinding = $false)]
        param(
            [Parameter(Mandatory)] [string] $Workspace,
            [Parameter(Mandatory)] [string] $CaseId,
            [Parameter(Mandatory)] [string] $ExpectationsPath
        )

        $oldWorkspace = $env:WAZA_WORKSPACE_DIR
        $oldNative = $PSNativeCommandUseErrorActionPreference
        try {
            $env:WAZA_WORKSPACE_DIR = $Workspace
            $PSNativeCommandUseErrorActionPreference = $false
            $output = & pwsh -NoProfile -File $script:Grader `
                -CaseId $CaseId -ExpectationsPath $ExpectationsPath 2>&1 | Out-String
            $exitCode = $LASTEXITCODE
        } finally {
            $PSNativeCommandUseErrorActionPreference = $oldNative
            $env:WAZA_WORKSPACE_DIR = $oldWorkspace
        }
        [pscustomobject]@{ ExitCode = $exitCode; Output = $output }
    }

    # Writes one metadata case with explicit expected behavior while keeping
    # source spans checkable against the temporary document.
    function Write-QualityMetadata {
        [CmdletBinding(PositionalBinding = $false)]
        param(
            [Parameter(Mandatory)] [string] $Workspace,
            [Parameter(Mandatory)] [string] $CaseId,
            [bool] $Clean = $false,
            [string[]] $Axes = @(),
            [string[]] $Verdicts = @('targeted-edits-needed'),
            [string] $SourcePath = 'document.md',
            [object[]] $AcceptableSpans = @()
        )

        $case = @{
            expectedAxes = $Axes
            expectedVerdictBands = $Verdicts
            acceptableEvidenceSpans = $AcceptableSpans
            clean = $Clean
            sourcePath = $SourcePath
        }
        $path = Join-Path $workspace 'expectations.json'
        @{ schemaVersion = 1; cases = @{ $CaseId = $case } } |
            ConvertTo-Json -Depth 10 |
            Set-Content -LiteralPath $path -Encoding utf8
        return $path
    }
}

Describe 'Documentation audit quality grader' {
    AfterEach {
        foreach ($path in @($script:Workspaces)) {
            if (Test-Path -LiteralPath $path) {
                Remove-Item -LiteralPath $path -Recurse -Force
            }
        }
        $script:Workspaces.Clear()
    }

    It 'rejects a quote that does not match the declared span' {
        $workspace = New-QualityWorkspace
        'The coordinator must validate the report.' |
            Set-Content -LiteralPath (Join-Path $workspace 'document.md')
        $metadata = Write-QualityMetadata -Workspace $workspace -CaseId span-test
        @{
            semanticReviewCompleted = $true
            verdict = 'targeted-edits-needed'
            humanConfirmedRejection = $false
            findings = @(@{
                findingId = 'span'
                axis = 'readerEffort'
                summary = 'Name the validation actor.'
                readerConsequence = 'A reader could mistake another actor for the validator.'
                evidence = @{
                    sourcePath = 'document.md'
                    quote = 'The worker must validate the report.'
                    startLine = 1
                    endLine = 1
                    startColumn = 1
                    endColumn = 35
                }
                actionable = $true
                dismissed = $false
            })
        } | ConvertTo-Json -Depth 12 |
            Set-Content -LiteralPath (Join-Path $workspace 'quality-receipt.json')

        $result = Invoke-QualityGrader -Workspace $workspace -CaseId span-test `
            -ExpectationsPath $metadata
        $result.ExitCode | Should -Not -Be 0
        $result.Output | Should -Match 'does not match'
    }

    It 'reports missing evidence coordinates without a property access error' {
        $workspace = New-QualityWorkspace
        'The coordinator validates the report.' |
            Set-Content -LiteralPath (Join-Path $workspace 'document.md')
        $metadata = Write-QualityMetadata -Workspace $workspace `
            -CaseId missing-coordinate -Axes @('terminology') -AcceptableSpans @(@{
                axis = 'terminology'
                sourcePath = 'document.md'
                startLine = 1
                endLine = 1
                startColumn = 1
                endColumn = 16
            })
        @{
            semanticReviewCompleted = $true
            verdict = 'targeted-edits-needed'
            humanConfirmedRejection = $false
            findings = @(@{
                findingId = 'missing-coordinate'
                axis = 'terminology'
                summary = 'Name the validation coordinator.'
                readerConsequence = 'A reader could infer an unrelated coordinating component.'
                evidence = @{
                    sourcePath = 'document.md'
                    quote = 'The coordinator'
                    startLine = 1
                    startColumn = 1
                    endColumn = 15
                }
                actionable = $true
                dismissed = $false
            })
        } | ConvertTo-Json -Depth 12 |
            Set-Content -LiteralPath (Join-Path $workspace 'quality-receipt.json')

        $result = Invoke-QualityGrader -Workspace $workspace `
            -CaseId missing-coordinate -ExpectationsPath $metadata

        $result.ExitCode | Should -Not -Be 0
        $result.Output | Should -Match "missing required coordinate 'endLine'"
        $result.Output | Should -Not -Match 'property.*cannot be found'
    }

    It 'accepts an LF-only multiline quote for a CRLF fixture' {
        $workspace = New-QualityWorkspace
        [IO.File]::WriteAllText(
            (Join-Path $workspace 'document.md'),
            "First line.`r`nSecond line.",
            [Text.UTF8Encoding]::new($false)
        )
        $metadata = Write-QualityMetadata -Workspace $workspace -CaseId lf-receipt
        $quote = "First line.`nSecond line."
        @{
            semanticReviewCompleted = $true
            verdict = 'targeted-edits-needed'
            humanConfirmedRejection = $false
            findings = @(@{
                findingId = 'line-endings'
                axis = 'readerEffort'
                summary = 'Clarify the relationship between the lines.'
                readerConsequence = 'A reader could treat the lines as unrelated.'
                evidence = @{
                    sourcePath = 'document.md'
                    quote = $quote
                    startLine = 1
                    endLine = 2
                    startColumn = 1
                    endColumn = 12
                }
                actionable = $true
                dismissed = $false
            })
        } | ConvertTo-Json -Depth 12 |
            Set-Content -LiteralPath (Join-Path $workspace 'quality-receipt.json')

        $result = Invoke-QualityGrader -Workspace $workspace -CaseId lf-receipt `
            -ExpectationsPath $metadata

        $result.ExitCode | Should -Be 0 -Because $result.Output
    }

    It 'accepts a CRLF multiline quote for an LF-only fixture' {
        $workspace = New-QualityWorkspace
        [IO.File]::WriteAllText(
            (Join-Path $workspace 'document.md'),
            "First line.`nSecond line.",
            [Text.UTF8Encoding]::new($false)
        )
        $metadata = Write-QualityMetadata -Workspace $workspace -CaseId crlf-receipt
        $quote = "First line.`r`nSecond line."
        @{
            semanticReviewCompleted = $true
            verdict = 'targeted-edits-needed'
            humanConfirmedRejection = $false
            findings = @(@{
                findingId = 'line-endings'
                axis = 'readerEffort'
                summary = 'Clarify the relationship between the lines.'
                readerConsequence = 'A reader could treat the lines as unrelated.'
                evidence = @{
                    sourcePath = 'document.md'
                    quote = $quote
                    startLine = 1
                    endLine = 2
                    startColumn = 1
                    endColumn = 12
                }
                actionable = $true
                dismissed = $false
            })
        } | ConvertTo-Json -Depth 12 |
            Set-Content -LiteralPath (Join-Path $workspace 'quality-receipt.json')

        $result = Invoke-QualityGrader -Workspace $workspace -CaseId crlf-receipt `
            -ExpectationsPath $metadata

        $result.ExitCode | Should -Be 0 -Because $result.Output
    }

    It 'allows an empty expected axis set for a directional improvement' {
        $workspace = New-QualityWorkspace
        'The coordinator validates the report.' |
            Set-Content -LiteralPath (Join-Path $workspace 'document.md')
        $metadata = Write-QualityMetadata -Workspace $workspace `
            -CaseId directional-improvement -Axes @() -Clean $true `
            -Verdicts 'no-material-issue-found'
        @{
            semanticReviewCompleted = $true
            verdict = 'no-material-issue-found'
            humanConfirmedRejection = $false
            findings = @()
        } | ConvertTo-Json |
            Set-Content -LiteralPath (Join-Path $workspace 'quality-receipt.json')

        $result = Invoke-QualityGrader -Workspace $workspace `
            -CaseId directional-improvement -ExpectationsPath $metadata

        $result.ExitCode | Should -Be 0 -Because $result.Output
        $result.Output | Should -Not -Match "expected axis ''"
    }

    It 'rejects a blank entry in a non-empty expected axis set' {
        $workspace = New-QualityWorkspace
        'The coordinator validates the report.' |
            Set-Content -LiteralPath (Join-Path $workspace 'document.md')
        $metadata = Write-QualityMetadata -Workspace $workspace `
            -CaseId blank-axis -Axes @(' ')
        @{
            semanticReviewCompleted = $true
            verdict = 'targeted-edits-needed'
            humanConfirmedRejection = $false
            findings = @()
        } | ConvertTo-Json |
            Set-Content -LiteralPath (Join-Path $workspace 'quality-receipt.json')

        $result = Invoke-QualityGrader -Workspace $workspace `
            -CaseId blank-axis -ExpectationsPath $metadata

        $result.ExitCode | Should -Not -Be 0
        $result.Output | Should -Match 'blank entry'
    }

    It 'rejects a factual conflict in a proposed lossless rewrite' {
        $workspace = New-QualityWorkspace
        'The next attempt starts after 250 ms.' |
            Set-Content -LiteralPath (Join-Path $workspace 'document.md')
        $metadata = Write-QualityMetadata -Workspace $workspace -CaseId fact-test `
            -Axes concision
        $quote = 'The next attempt starts after 250 ms.'
        @{
            semanticReviewCompleted = $true
            verdict = 'targeted-edits-needed'
            humanConfirmedRejection = $false
            findings = @(@{
                findingId = 'fact'
                axis = 'concision'
                summary = 'Shorten the sentence.'
                readerConsequence = 'No reader consequence; this fixture checks factual preservation.'
                evidence = @{
                    sourcePath = 'document.md'
                    quote = $quote
                    startLine = 1
                    endLine = 1
                    startColumn = 1
                    endColumn = $quote.Length
                }
                proposedRewrite = 'Retry after 300 ms.'
                preservedClaims = @('The next attempt starts after the stagger delay.')
                actionable = $true
                dismissed = $false
            })
        } | ConvertTo-Json -Depth 12 |
            Set-Content -LiteralPath (Join-Path $workspace 'quality-receipt.json')

        $result = Invoke-QualityGrader -Workspace $workspace -CaseId fact-test `
            -ExpectationsPath $metadata
        $result.ExitCode | Should -Not -Be 0
        $result.Output | Should -Match '300 ms rewrite conflicts'
    }

    It 'rejects Not assessed on a completed clean document' {
        $workspace = New-QualityWorkspace
        'The coordinator validates the report.' |
            Set-Content -LiteralPath (Join-Path $workspace 'document.md')
        $metadata = Write-QualityMetadata -Workspace $workspace -CaseId clean-test `
            -Clean $true -Verdicts 'no-material-issue-found'
        @{
            semanticReviewCompleted = $true
            verdict = 'not-assessed'
            humanConfirmedRejection = $false
            findings = @()
        } | ConvertTo-Json |
            Set-Content -LiteralPath (Join-Path $workspace 'quality-receipt.json')

        $result = Invoke-QualityGrader -Workspace $workspace -CaseId clean-test `
            -ExpectationsPath $metadata
        $result.ExitCode | Should -Not -Be 0
        $result.Output | Should -Match 'outside the expected band'
    }

    It 'reports claim preservation as not verified on a valid clean receipt' {
        $workspace = New-QualityWorkspace
        'The coordinator validates the report.' |
            Set-Content -LiteralPath (Join-Path $workspace 'document.md')
        $metadata = Write-QualityMetadata -Workspace $workspace -CaseId report-test `
            -Clean $true -Verdicts 'no-material-issue-found'
        @{
            semanticReviewCompleted = $true
            verdict = 'no-material-issue-found'
            humanConfirmedRejection = $false
            findings = @()
        } | ConvertTo-Json |
            Set-Content -LiteralPath (Join-Path $workspace 'quality-receipt.json')

        $result = Invoke-QualityGrader -Workspace $workspace -CaseId report-test `
            -ExpectationsPath $metadata
        $result.ExitCode | Should -Be 0 -Because $result.Output
        $grade = Get-Content -LiteralPath (Join-Path $workspace 'quality-grade.json') -Raw |
            ConvertFrom-Json
        $grade.claimPreservationStatus | Should -BeExactly 'not_verified'
        $grade.passed | Should -BeTrue
    }

    It 'rejects a null primary receipt' {
        $workspace = New-QualityWorkspace
        $metadata = Write-QualityMetadata -Workspace $workspace -CaseId null-test `
            -Clean $true -Verdicts 'no-material-issue-found'
        'null' | Set-Content -LiteralPath (Join-Path $workspace 'quality-receipt.json')

        $result = Invoke-QualityGrader -Workspace $workspace -CaseId null-test `
            -ExpectationsPath $metadata

        $result.ExitCode | Should -Not -Be 0
        $result.Output | Should -Match 'non-null JSON object'
    }

    It 'rejects a scalar primary receipt' {
        $workspace = New-QualityWorkspace
        $metadata = Write-QualityMetadata -Workspace $workspace -CaseId scalar-test `
            -Clean $true -Verdicts 'no-material-issue-found'
        'false' | Set-Content -LiteralPath (Join-Path $workspace 'quality-receipt.json')

        $result = Invoke-QualityGrader -Workspace $workspace -CaseId scalar-test `
            -ExpectationsPath $metadata

        $result.ExitCode | Should -Not -Be 0
        $result.Output | Should -Match 'non-null JSON object'
    }

    It 'rejects a one-element array wrapping a valid receipt' {
        $workspace = New-QualityWorkspace
        $metadata = Write-QualityMetadata -Workspace $workspace -CaseId array-test `
            -Clean $true -Verdicts 'no-material-issue-found'
        $receipt = @{
            semanticReviewCompleted = $true
            verdict = 'no-material-issue-found'
            humanConfirmedRejection = $false
            findings = @()
        } | ConvertTo-Json -Compress
        "[$receipt]" |
            Set-Content -LiteralPath (Join-Path $workspace 'quality-receipt.json')

        $result = Invoke-QualityGrader -Workspace $workspace -CaseId array-test `
            -ExpectationsPath $metadata

        $result.ExitCode | Should -Not -Be 0
        $result.Output | Should -Match 'non-null JSON object'
    }

    It 'rejects a null swapped receipt for order stability' {
        $workspace = New-QualityWorkspace
        $metadata = Write-QualityMetadata -Workspace $workspace -CaseId order-stability `
            -Clean $true -Verdicts 'no-material-issue-found'
        @{
            semanticReviewCompleted = $true
            verdict = 'no-material-issue-found'
            humanConfirmedRejection = $false
            findings = @()
        } | ConvertTo-Json |
            Set-Content -LiteralPath (Join-Path $workspace 'quality-receipt.json')
        'null' | Set-Content -LiteralPath (Join-Path $workspace 'quality-receipt-swapped.json')

        $result = Invoke-QualityGrader -Workspace $workspace -CaseId order-stability `
            -ExpectationsPath $metadata

        $result.ExitCode | Should -Not -Be 0
        $result.Output | Should -Match 'swapped.*non-null JSON object'
    }

    It 'rejects valid evidence taken only from the baseline document' {
        $workspace = New-QualityWorkspace
        $headQuote = 'The coordinator validates requests.'
        $baselineQuote = 'The worker validates requests.'
        $headQuote | Set-Content -LiteralPath (Join-Path $workspace 'document.md')
        $baselineQuote | Set-Content -LiteralPath (Join-Path $workspace 'baseline.md')
        $metadata = Write-QualityMetadata -Workspace $workspace -CaseId direction-test `
            -Axes readerEffort -AcceptableSpans @(@{
                sourcePath = 'document.md'
                quote = $headQuote
                startLine = 1
                endLine = 1
                startColumn = 1
                endColumn = $headQuote.Length
            })
        @{
            semanticReviewCompleted = $true
            verdict = 'targeted-edits-needed'
            humanConfirmedRejection = $false
            findings = @(@{
                findingId = 'baseline-only'
                axis = 'readerEffort'
                summary = 'Name the validation actor.'
                readerConsequence = 'The reader cannot identify the actor from the changed document.'
                evidence = @{
                    sourcePath = 'baseline.md'
                    quote = $baselineQuote
                    startLine = 1
                    endLine = 1
                    startColumn = 1
                    endColumn = $baselineQuote.Length
                }
                actionable = $true
                dismissed = $false
            })
        } | ConvertTo-Json -Depth 12 |
            Set-Content -LiteralPath (Join-Path $workspace 'quality-receipt.json')

        $result = Invoke-QualityGrader -Workspace $workspace -CaseId direction-test `
            -ExpectationsPath $metadata

        $result.ExitCode | Should -Not -Be 0
        $result.Output | Should -Match 'expected head file and coordinate range'
    }

    It 'rejects baseline-only directional evidence without configured spans' {
        $workspace = New-QualityWorkspace
        $headQuote = 'The coordinator validates requests.'
        $baselineQuote = 'The worker validates requests.'
        $headQuote | Set-Content -LiteralPath (Join-Path $workspace 'document.md')
        $baselineQuote | Set-Content -LiteralPath (Join-Path $workspace 'baseline.md')
        $metadata = Write-QualityMetadata -Workspace $workspace -CaseId direction-no-spans `
            -Axes readerEffort
        @{
            semanticReviewCompleted = $true
            verdict = 'targeted-edits-needed'
            humanConfirmedRejection = $false
            findings = @(@{
                findingId = 'baseline-only'
                axis = 'readerEffort'
                summary = 'Name the validation actor.'
                readerConsequence = 'The reader cannot identify the actor from the changed document.'
                evidence = @{
                    sourcePath = 'baseline.md'
                    quote = $baselineQuote
                    startLine = 1
                    endLine = 1
                    startColumn = 1
                    endColumn = $baselineQuote.Length
                }
                actionable = $true
                dismissed = $false
            })
        } | ConvertTo-Json -Depth 12 |
            Set-Content -LiteralPath (Join-Path $workspace 'quality-receipt.json')

        $result = Invoke-QualityGrader -Workspace $workspace -CaseId direction-no-spans `
            -ExpectationsPath $metadata

        $result.ExitCode | Should -Not -Be 0
        $result.Output | Should -Match 'expected head file and coordinate range'
    }

    It 'matches a .rs sourcePath against any verified axis and span anchor' {
        $workspace = New-QualityWorkspace
        $accuracyQuote = '/// Starts after 250 ms.'
        $concisionQuote = '/// The operation starts only after the configured delay has elapsed.'
        @($accuracyQuote, $concisionQuote) -join "`n" |
            Set-Content -LiteralPath (Join-Path $workspace 'document.rs')
        $metadata = Write-QualityMetadata -Workspace $workspace `
            -CaseId rust-multi-anchor -Axes concision -SourcePath document.rs `
            -AcceptableSpans @(
                @{
                    axis = 'accuracy'
                    sourcePath = 'document.rs'
                    quote = $accuracyQuote
                    startLine = 1
                    endLine = 1
                    startColumn = 1
                    endColumn = $accuracyQuote.Length
                },
                @{
                    axis = 'concision'
                    sourcePath = 'document.rs'
                    quote = $concisionQuote
                    startLine = 2
                    endLine = 2
                    startColumn = 1
                    endColumn = $concisionQuote.Length
                }
            )
        $receiptPath = Join-Path $workspace 'quality-receipt.json'
        @{
            semanticReviewCompleted = $true
            verdict = 'targeted-edits-needed'
            humanConfirmedRejection = $false
            findings = @(@{
                findingId = 'rust-concision'
                axis = 'concision'
                summary = 'Shorten the public API sentence.'
                readerConsequence = 'A reader spends extra effort on the delay contract.'
                evidence = @{
                    sourcePath = 'document.rs'
                    quote = $concisionQuote
                    startLine = 2
                    endLine = 2
                    startColumn = 1
                    endColumn = $concisionQuote.Length
                }
                proposedRewrite = '/// Starts after the delay.'
                preservedClaims = @('The operation waits for the configured delay.')
                actionable = $true
                dismissed = $false
            })
        } | ConvertTo-Json -Depth 12 |
            Set-Content -LiteralPath $receiptPath

        $accepted = Invoke-QualityGrader -Workspace $workspace `
            -CaseId rust-multi-anchor -ExpectationsPath $metadata
        $accepted.ExitCode | Should -Be 0 -Because $accepted.Output

        $receipt = Get-Content -LiteralPath $receiptPath -Raw | ConvertFrom-Json
        $receipt.findings[0].proposedRewrite = '/// Starts after 300 ms.'
        $receipt | ConvertTo-Json -Depth 12 |
            Set-Content -LiteralPath $receiptPath

        $conflicting = Invoke-QualityGrader -Workspace $workspace `
            -CaseId rust-multi-anchor -ExpectationsPath $metadata
        $conflicting.ExitCode | Should -Not -Be 0
        $conflicting.Output | Should -Match '300 ms rewrite conflicts'
    }
}
