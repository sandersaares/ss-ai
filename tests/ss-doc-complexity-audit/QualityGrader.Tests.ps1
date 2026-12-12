#Requires -Version 7.6

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $true

BeforeAll {
    Set-StrictMode -Version Latest
    $ErrorActionPreference = 'Stop'
    $PSNativeCommandUseErrorActionPreference = $true

    $script:Repository = Split-Path -Parent (Split-Path -Parent $PSScriptRoot)
    $script:Grader = Join-Path $script:Repository `
        'dev\ss-doc-complexity-audit\evals\Test-DocAuditQuality.ps1'
    $script:Workspaces = [Collections.Generic.List[string]]::new()

    # Creates an isolated quality workspace under the OS temporary root. This
    # test suite owns cleanup and Pester removes each workspace in AfterEach;
    # the grader does not own or remove these directories.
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
            [object[]] $AcceptableSpans = @(),
            [object[]] $ProhibitedFindings = @()
        )

        $case = @{
            expectedAxes = $Axes
            expectedVerdictBands = $Verdicts
            acceptableEvidenceSpans = $AcceptableSpans
            clean = $Clean
            sourcePath = $SourcePath
            prohibitedFindings = $ProhibitedFindings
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

    It 'allows active secondary findings that do not match prohibited findings' {
        $workspace = New-QualityWorkspace
        $quote = 'The relocation state is frozen.'
        $quote | Set-Content -LiteralPath (Join-Path $workspace 'document.md')
        $metadata = Write-QualityMetadata -Workspace $workspace `
            -CaseId allowed-secondary -Axes @() `
            -Verdicts @('no-material-issue-found', 'targeted-edits-needed') `
            -ProhibitedFindings @(
                @{ axis = 'concision'; description = 'Do not penalize expanded prose.' },
                @{ pattern = '(?i)\bexhausts\b'; description = 'Do not repeat obtuse wording.' }
            )
        @{
            semanticReviewCompleted = $true
            verdict = 'targeted-edits-needed'
            humanConfirmedRejection = $false
            findings = @(@{
                findingId = 'secondary-ambiguity'
                axis = 'accuracy'
                summary = 'Define how frozen relocation state relates to updates.'
                readerConsequence = 'A reader could infer that updates cannot make progress.'
                evidence = @{
                    sourcePath = 'document.md'
                    quote = $quote
                    startLine = 1
                    endLine = 1
                    startColumn = 1
                    endColumn = $quote.Length
                }
                actionable = $true
                dismissed = $false
            })
        } | ConvertTo-Json -Depth 12 |
            Set-Content -LiteralPath (Join-Path $workspace 'quality-receipt.json')

        $result = Invoke-QualityGrader -Workspace $workspace `
            -CaseId allowed-secondary -ExpectationsPath $metadata

        $result.ExitCode | Should -Be 0 -Because $result.Output
    }

    It 'rejects an active finding on a prohibited axis' {
        $workspace = New-QualityWorkspace
        $quote = 'The operation changes the descriptor state after a successful call.'
        $quote | Set-Content -LiteralPath (Join-Path $workspace 'document.md')
        $metadata = Write-QualityMetadata -Workspace $workspace `
            -CaseId prohibited-axis -Axes @() `
            -ProhibitedFindings @(
                @{ axis = 'concision'; description = 'Do not penalize expanded prose.' }
            )
        @{
            semanticReviewCompleted = $true
            verdict = 'targeted-edits-needed'
            humanConfirmedRejection = $false
            findings = @(@{
                findingId = 'concision-regression'
                axis = 'concision'
                summary = 'Shorten the sentence.'
                readerConsequence = 'The reader must process unnecessary wording.'
                evidence = @{
                    sourcePath = 'document.md'
                    quote = $quote
                    startLine = 1
                    endLine = 1
                    startColumn = 1
                    endColumn = $quote.Length
                }
                proposedRewrite = 'The successful call changes descriptor state.'
                preservedClaims = @('The call changes descriptor state after success.')
                actionable = $true
                dismissed = $false
            })
        } | ConvertTo-Json -Depth 12 |
            Set-Content -LiteralPath (Join-Path $workspace 'quality-receipt.json')

        $result = Invoke-QualityGrader -Workspace $workspace `
            -CaseId prohibited-axis -ExpectationsPath $metadata

        $result.ExitCode | Should -Not -Be 0
        $result.Output | Should -Match "concision-regression.*Do not penalize expanded prose"
    }

    It 'rejects an active finding matching a prohibited pattern' {
        $workspace = New-QualityWorkspace
        $quote = 'The worker exhausts the batch.'
        $quote | Set-Content -LiteralPath (Join-Path $workspace 'document.md')
        $metadata = Write-QualityMetadata -Workspace $workspace `
            -CaseId prohibited-pattern -Axes @() `
            -ProhibitedFindings @(
                @{ pattern = '(?i)\bexhausts\b'; description = 'Do not repeat obtuse wording.' }
            )
        @{
            semanticReviewCompleted = $true
            verdict = 'targeted-edits-needed'
            humanConfirmedRejection = $false
            findings = @(@{
                findingId = 'wording-regression'
                axis = 'terminology'
                summary = 'The text says that the worker exhausts the batch.'
                readerConsequence = 'A reader could misinterpret the operation.'
                evidence = @{
                    sourcePath = 'document.md'
                    quote = $quote
                    startLine = 1
                    endLine = 1
                    startColumn = 1
                    endColumn = $quote.Length
                }
                actionable = $true
                dismissed = $false
            })
        } | ConvertTo-Json -Depth 12 |
            Set-Content -LiteralPath (Join-Path $workspace 'quality-receipt.json')

        $result = Invoke-QualityGrader -Workspace $workspace `
            -CaseId prohibited-pattern -ExpectationsPath $metadata

        $result.ExitCode | Should -Not -Be 0
        $result.Output | Should -Match "wording-regression.*Do not repeat obtuse wording"
    }

    It 'matches prohibited patterns against quotedSpan evidence' {
        $workspace = New-QualityWorkspace
        $quote = 'The worker exhausts the batch.'
        $quote | Set-Content -LiteralPath (Join-Path $workspace 'document.md')
        $metadata = Write-QualityMetadata -Workspace $workspace `
            -CaseId prohibited-quoted-span -Axes @() `
            -ProhibitedFindings @(
                @{ pattern = '(?i)\bworker exhausts\b'; description = 'Do not repeat obtuse wording.' }
            )
        @{
            semanticReviewCompleted = $true
            verdict = 'targeted-edits-needed'
            humanConfirmedRejection = $false
            findings = @(@{
                findingId = 'quoted-span-regression'
                axis = 'terminology'
                summary = 'Replace the uncommon verb.'
                readerConsequence = 'A reader could misinterpret the operation.'
                evidence = @{
                    sourcePath = 'document.md'
                    quotedSpan = $quote
                    startLine = 1
                    endLine = 1
                    startColumn = 1
                    endColumn = $quote.Length
                }
                actionable = $true
                dismissed = $false
            })
        } | ConvertTo-Json -Depth 12 |
            Set-Content -LiteralPath (Join-Path $workspace 'quality-receipt.json')

        $result = Invoke-QualityGrader -Workspace $workspace `
            -CaseId prohibited-quoted-span -ExpectationsPath $metadata

        $result.ExitCode | Should -Not -Be 0
        $result.Output | Should -Match 'quoted-span-regression.*Do not repeat obtuse wording'
    }

    It 'rejects a prohibited axis whose casing is unsupported' {
        $workspace = New-QualityWorkspace
        'The operation changes descriptor state.' |
            Set-Content -LiteralPath (Join-Path $workspace 'document.md')
        $metadata = Write-QualityMetadata -Workspace $workspace `
            -CaseId prohibited-axis-casing -Axes @() `
            -ProhibitedFindings @(
                @{ axis = 'Concision'; description = 'Do not penalize expanded prose.' }
            )
        @{
            semanticReviewCompleted = $true
            verdict = 'targeted-edits-needed'
            humanConfirmedRejection = $false
            findings = @()
        } | ConvertTo-Json -Depth 12 |
            Set-Content -LiteralPath (Join-Path $workspace 'quality-receipt.json')

        $result = Invoke-QualityGrader -Workspace $workspace `
            -CaseId prohibited-axis-casing -ExpectationsPath $metadata

        $result.ExitCode | Should -Not -Be 0
        $result.Output | Should -Match "unsupported axis 'Concision'"
    }

    It 'rejects a receipt finding whose axis casing is unsupported' {
        $workspace = New-QualityWorkspace
        $quote = 'The operation changes descriptor state.'
        $quote | Set-Content -LiteralPath (Join-Path $workspace 'document.md')
        $metadata = Write-QualityMetadata -Workspace $workspace `
            -CaseId receipt-axis-casing -Axes concision
        @{
            semanticReviewCompleted = $true
            verdict = 'targeted-edits-needed'
            humanConfirmedRejection = $false
            findings = @(@{
                findingId = 'mis-cased-axis'
                axis = 'Concision'
                summary = 'Shorten the sentence.'
                readerConsequence = 'A reader must process unnecessary wording.'
                evidence = @{
                    sourcePath = 'document.md'
                    quote = $quote
                    startLine = 1
                    endLine = 1
                    startColumn = 1
                    endColumn = $quote.Length
                }
                proposedRewrite = 'The operation changes state.'
                preservedClaims = @('The operation changes descriptor state.')
                actionable = $true
                dismissed = $false
            })
        } | ConvertTo-Json -Depth 12 |
            Set-Content -LiteralPath (Join-Path $workspace 'quality-receipt.json')

        $result = Invoke-QualityGrader -Workspace $workspace `
            -CaseId receipt-axis-casing -ExpectationsPath $metadata

        $result.ExitCode | Should -Not -Be 0
        $result.Output | Should -Match "mis-cased-axis.*unsupported axis 'Concision'"
    }

    It 'matches only provider ambiguity wording in directional expectations' {
        $expectationsPath = Join-Path $script:Repository `
            'evals\ss-doc-complexity-audit\grader-metadata\quality-expectations.json'
        $expectations = Get-Content -LiteralPath $expectationsPath -Raw | ConvertFrom-Json
        foreach ($caseId in @(
            'directional-arty-io-handle-improved',
            'directional-arty-io-mod-improved'
        )) {
            $rule = @($expectations.cases.$caseId.prohibitedFindings |
                Where-Object { $_.description -eq "Fixed unqualified 'provider' ambiguity must not recur." })

            $rule.Count | Should -Be 1
            'The term provider is ambiguous' | Should -Match $rule[0].pattern
            'a generic provider implementation' | Should -Not -Match $rule[0].pattern
        }
    }

    It 'rejects an active prohibited-rule finding from a baseline source' {
        $workspace = New-QualityWorkspace
        $quote = 'The worker completes the batch.'
        $quote | Set-Content -LiteralPath (Join-Path $workspace 'document.rs')
        $quote | Set-Content -LiteralPath (Join-Path $workspace 'baseline.rs')
        $metadata = Write-QualityMetadata -Workspace $workspace `
            -CaseId prohibited-source-path -Axes @() -SourcePath document.rs `
            -ProhibitedFindings @(
                @{ pattern = 'does-not-match'; description = 'Do not repeat the regression.' }
            )
        @{
            semanticReviewCompleted = $true
            verdict = 'targeted-edits-needed'
            humanConfirmedRejection = $false
            findings = @(@{
                findingId = 'baseline-only-finding'
                axis = 'accuracy'
                summary = 'Clarify which component completes the batch.'
                readerConsequence = 'A reader could infer an unrelated component performs the work.'
                evidence = @{
                    sourcePath = 'baseline.rs'
                    quote = $quote
                    startLine = 1
                    endLine = 1
                    startColumn = 1
                    endColumn = $quote.Length
                }
                actionable = $true
                dismissed = $false
            })
        } | ConvertTo-Json -Depth 12 |
            Set-Content -LiteralPath (Join-Path $workspace 'quality-receipt.json')

        $result = Invoke-QualityGrader -Workspace $workspace `
            -CaseId prohibited-source-path -ExpectationsPath $metadata

        $result.ExitCode | Should -Not -Be 0
        $result.Output | Should -Match "baseline-only-finding.*baseline\.rs.*document\.rs"
    }

    It 'does not match ordinary retain and provider wording in secondary findings' {
        $workspace = New-QualityWorkspace
        $quote = 'The assignment moves to the replacement.'
        $quote | Set-Content -LiteralPath (Join-Path $workspace 'document.md')
        $metadata = Write-QualityMetadata -Workspace $workspace `
            -CaseId legitimate-secondary -Axes @() `
            -ProhibitedFindings @(
                @{
                    pattern = '(?i)[''"\x60]retains?[''"\x60]|\bretains?\b[^\n]{0,30}\b(?:keeps?|complex|stilted|convoluted|jargon|terminology)'
                    description = 'Do not repeat the retain wording defect.'
                },
                @{
                    pattern = '(?i)(?:unqualified|bare|generic|unspecified|ambiguous)\s+(?:term\s+)?[''"\x60]?provider[''"\x60]?|[''"\x60]provider[''"\x60]\s+(?:is|without)\s+(?:unqualified|ambiguous|qualifier)'
                    description = 'Do not repeat provider ambiguity.'
                }
            )
        @{
            semanticReviewCompleted = $true
            verdict = 'targeted-edits-needed'
            humanConfirmedRejection = $false
            findings = @(
                @{
                    findingId = 'retain-question'
                    axis = 'accuracy'
                    summary = 'Does the clone retain the original assignment after relocation?'
                    readerConsequence = 'A reader could infer the wrong assignment lifetime.'
                    evidence = @{
                        sourcePath = 'document.md'
                        quote = $quote
                        startLine = 1
                        endLine = 1
                        startColumn = 1
                        endColumn = $quote.Length
                    }
                    actionable = $true
                    dismissed = $false
                },
                @{
                    findingId = 'provider-thread-question'
                    axis = 'readerEffort'
                    summary = 'It is unclear which thread runs the options provider.'
                    readerConsequence = 'A maintainer could apply the options from the wrong thread.'
                    evidence = @{
                        sourcePath = 'document.md'
                        quote = $quote
                        startLine = 1
                        endLine = 1
                        startColumn = 1
                        endColumn = $quote.Length
                    }
                    actionable = $true
                    dismissed = $false
                }
            )
        } | ConvertTo-Json -Depth 12 |
            Set-Content -LiteralPath (Join-Path $workspace 'quality-receipt.json')

        $result = Invoke-QualityGrader -Workspace $workspace `
            -CaseId legitimate-secondary -ExpectationsPath $metadata

        $result.ExitCode | Should -Be 0 -Because $result.Output
    }

    It 'ignores dismissed findings when checking prohibited findings' {
        $workspace = New-QualityWorkspace
        $quote = 'The provider is selected by the caller.'
        $quote | Set-Content -LiteralPath (Join-Path $workspace 'document.md')
        $metadata = Write-QualityMetadata -Workspace $workspace `
            -CaseId dismissed-prohibited -Axes @() `
            -Verdicts @('no-material-issue-found', 'targeted-edits-needed') `
            -ProhibitedFindings @(
                @{
                    pattern = '(?i)(?:unqualified|bare|generic|unspecified|ambiguous)\s+(?:term\s+)?[''"\x60]?provider[''"\x60]?'
                    description = 'Do not repeat provider ambiguity.'
                }
            )
        $receipt = @{
            semanticReviewCompleted = $true
            verdict = 'no-material-issue-found'
            humanConfirmedRejection = $false
            findings = @(@{
                findingId = 'dismissed-provider'
                axis = 'terminology'
                summary = 'The provider is an unqualified provider.'
                readerConsequence = 'A reader might infer an unspecified provider.'
                evidence = @{
                    sourcePath = 'document.md'
                    quote = $quote
                    startLine = 1
                    endLine = 1
                    startColumn = 1
                    endColumn = $quote.Length
                }
                actionable = $true
                dismissed = $true
            })
        }
        $receipt | ConvertTo-Json -Depth 12 |
            Set-Content -LiteralPath (Join-Path $workspace 'quality-receipt.json')

        $result = Invoke-QualityGrader -Workspace $workspace `
            -CaseId dismissed-prohibited -ExpectationsPath $metadata

        $result.ExitCode | Should -Be 0 -Because $result.Output

        $receipt.findings[0].dismissed = $false
        $receipt | ConvertTo-Json -Depth 12 |
            Set-Content -LiteralPath (Join-Path $workspace 'quality-receipt.json')

        $activeResult = Invoke-QualityGrader -Workspace $workspace `
            -CaseId dismissed-prohibited -ExpectationsPath $metadata

        $activeResult.ExitCode | Should -Not -Be 0
        $activeResult.Output | Should -Match 'dismissed-provider.*Do not repeat provider ambiguity'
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

    It 'rejects humanConfirmedRejection regardless of verdict' {
        $workspace = New-QualityWorkspace
        'The coordinator validates the report.' |
            Set-Content -LiteralPath (Join-Path $workspace 'document.md')
        $metadata = Write-QualityMetadata -Workspace $workspace `
            -CaseId human-confirmation -Verdicts 'targeted-edits-needed'
        @{
            semanticReviewCompleted = $true
            verdict = 'targeted-edits-needed'
            humanConfirmedRejection = $true
            findings = @()
        } | ConvertTo-Json |
            Set-Content -LiteralPath (Join-Path $workspace 'quality-receipt.json')

        $result = Invoke-QualityGrader -Workspace $workspace `
            -CaseId human-confirmation -ExpectationsPath $metadata

        $result.ExitCode | Should -Not -Be 0
        $result.Output | Should -Match 'cannot confirm a human rejection'
    }

    It 'rejects the rejection verdict regardless of humanConfirmedRejection' {
        $workspace = New-QualityWorkspace
        'The coordinator validates the report.' |
            Set-Content -LiteralPath (Join-Path $workspace 'document.md')
        $metadata = Write-QualityMetadata -Workspace $workspace `
            -CaseId rejection-verdict -Verdicts 'reject-not-understandable-enough'
        @{
            semanticReviewCompleted = $true
            verdict = 'reject-not-understandable-enough'
            humanConfirmedRejection = $false
            findings = @()
        } | ConvertTo-Json |
            Set-Content -LiteralPath (Join-Path $workspace 'quality-receipt.json')

        $result = Invoke-QualityGrader -Workspace $workspace `
            -CaseId rejection-verdict -ExpectationsPath $metadata

        $result.ExitCode | Should -Not -Be 0
        $result.Output | Should -Match 'cannot emit a rejection verdict'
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

    It 'rejects <Name> in a normalized-equivalent swapped receipt' -ForEach @(
        @{
            Name = 'incomplete semantic review'
            Mutation = 'semantic'
            Diagnostic = 'Semantic review was not completed'
        },
        @{
            Name = 'human-confirmed rejection'
            Mutation = 'human-confirmation'
            Diagnostic = 'cannot confirm a human rejection'
        },
        @{
            Name = 'invalid evidence coordinates'
            Mutation = 'coordinates'
            Diagnostic = 'exceeds its line'
        }
    ) {
        $workspace = New-QualityWorkspace
        $quote = 'The coordinator validates the report.'
        $quote | Set-Content -LiteralPath (Join-Path $workspace 'first.md')
        $metadata = Write-QualityMetadata -Workspace $workspace `
            -CaseId order-stability -Verdicts 'targeted-edits-needed' `
            -SourcePath first.md
        $primary = @{
            semanticReviewCompleted = $true
            verdict = 'targeted-edits-needed'
            humanConfirmedRejection = $false
            findings = @(@{
                findingId = 'normalized-finding'
                axis = 'readerEffort'
                summary = 'Clarify what the validation checks.'
                readerConsequence = 'The reader might validate the wrong report properties.'
                evidence = @{
                    sourcePath = 'first.md'
                    quote = $quote
                    startLine = 1
                    endLine = 1
                    startColumn = 1
                    endColumn = $quote.Length
                }
                actionable = $false
                dismissed = $true
            })
        }
        $swapped = $primary | ConvertTo-Json -Depth 12 | ConvertFrom-Json
        switch ($Mutation) {
            semantic { $swapped.semanticReviewCompleted = $false }
            human-confirmation { $swapped.humanConfirmedRejection = $true }
            coordinates {
                $swapped.findings[0].evidence.startColumn = $quote.Length + 1
                $swapped.findings[0].evidence.endColumn = $quote.Length + 1
            }
        }
        $primary | ConvertTo-Json -Depth 12 |
            Set-Content -LiteralPath (Join-Path $workspace 'quality-receipt.json')
        $swapped | ConvertTo-Json -Depth 12 |
            Set-Content -LiteralPath (Join-Path $workspace 'quality-receipt-swapped.json')

        $result = Invoke-QualityGrader -Workspace $workspace `
            -CaseId order-stability -ExpectationsPath $metadata

        $result.ExitCode | Should -Not -Be 0
        $result.Output | Should -Match $Diagnostic
        $result.Output | Should -Not -Match 'File-order swap changed normalized findings or verdict'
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

    It 'reports the finding index and type for array-shaped primary evidence' {
        $workspace = New-QualityWorkspace
        $quote = 'The coordinator validates requests.'
        $quote | Set-Content -LiteralPath (Join-Path $workspace 'document.md')
        $metadata = Write-QualityMetadata -Workspace $workspace `
            -CaseId array-evidence -Axes readerEffort
        @{
            semanticReviewCompleted = $true
            verdict = 'targeted-edits-needed'
            humanConfirmedRejection = $false
            findings = @(@{
                findingId = 'array-evidence'
                axis = 'readerEffort'
                summary = 'Name the validation scope.'
                readerConsequence = 'A reader might validate a different request set.'
                evidence = @(@{
                    sourcePath = 'document.md'
                    quote = $quote
                    startLine = 1
                    endLine = 1
                    startColumn = 1
                    endColumn = $quote.Length
                })
                actionable = $true
                dismissed = $false
            })
        } | ConvertTo-Json -Depth 12 |
            Set-Content -LiteralPath (Join-Path $workspace 'quality-receipt.json')

        $result = Invoke-QualityGrader -Workspace $workspace `
            -CaseId array-evidence -ExpectationsPath $metadata

        $result.ExitCode | Should -Not -Be 0
        $result.Output | Should -Match 'findings\[0\]\.evidence: expected single JSON object, got array'
    }

    It 'matches relational anchors through verified supporting evidence' {
        $workspace = New-QualityWorkspace
        $primaryQuote = 'The coordinator validates the report.'
        $supportQuote = 'Validation completes before publication.'
        @($primaryQuote, $supportQuote) -join "`n" |
            Set-Content -LiteralPath (Join-Path $workspace 'document.md')
        $metadata = Write-QualityMetadata -Workspace $workspace `
            -CaseId supporting-anchor -Axes readerEffort -AcceptableSpans @(@{
                axis = 'readerEffort'
                sourcePath = 'document.md'
                startLine = 2
                endLine = 2
                startColumn = 1
                endColumn = $supportQuote.Length
            })
        $receipt = @{
            semanticReviewCompleted = $true
            verdict = 'targeted-edits-needed'
            humanConfirmedRejection = $false
            findings = @(@{
                findingId = 'relational-anchor'
                axis = 'readerEffort'
                summary = 'Clarify how validation relates to publication.'
                readerConsequence = 'A reader could publish the report before validation.'
                evidence = @{
                    sourcePath = 'document.md'
                    quote = $primaryQuote
                    startLine = 1
                    endLine = 1
                    startColumn = 1
                    endColumn = $primaryQuote.Length
                }
                supportingEvidence = @(@{
                    sourcePath = 'document.md'
                    quote = $supportQuote
                    startLine = 2
                    endLine = 2
                    startColumn = 1
                    endColumn = $supportQuote.Length
                })
                actionable = $true
                dismissed = $false
            })
        }
        $receiptPath = Join-Path $workspace 'quality-receipt.json'
        $receipt | ConvertTo-Json -Depth 12 |
            Set-Content -LiteralPath $receiptPath

        $verified = Invoke-QualityGrader -Workspace $workspace `
            -CaseId supporting-anchor -ExpectationsPath $metadata
        $verified.ExitCode | Should -Be 0 -Because $verified.Output

        $receipt.findings[0].supportingEvidence[0].quote =
            'Publication completes before validation.'
        $receipt | ConvertTo-Json -Depth 12 |
            Set-Content -LiteralPath $receiptPath

        $unverified = Invoke-QualityGrader -Workspace $workspace `
            -CaseId supporting-anchor -ExpectationsPath $metadata
        $unverified.ExitCode | Should -Not -Be 0
        $unverified.Output | Should -Match 'Evidence quote does not match'
        $unverified.Output | Should -Match 'No active finding cites a verified expected'
    }

    It 'scopes prohibited findings to overlapping primary evidence lines' {
        $workspace = New-QualityWorkspace
        $lines = @(
            'The worker prepares the batch.',
            'The coordinator validates the batch.',
            'The worker publishes the batch.',
            'The caller observes completion.'
        )
        $lines -join "`n" |
            Set-Content -LiteralPath (Join-Path $workspace 'document.md')
        $metadata = Write-QualityMetadata -Workspace $workspace `
            -CaseId line-scoped-prohibition -Axes @() -ProhibitedFindings @(@{
                axis = 'readerEffort'
                startLine = 2
                endLine = 3
                description = 'Do not report the protected validation and publication passage.'
            })
        $receipt = @{
            semanticReviewCompleted = $true
            verdict = 'targeted-edits-needed'
            humanConfirmedRejection = $false
            findings = @(@{
                findingId = 'line-scoped'
                axis = 'readerEffort'
                summary = 'Clarify the coordinating actor.'
                readerConsequence = 'A reader could identify the wrong actor.'
                evidence = @{
                    sourcePath = 'document.md'
                    quote = $lines[1]
                    startLine = 2
                    endLine = 2
                    startColumn = 1
                    endColumn = $lines[1].Length
                }
                actionable = $true
                dismissed = $false
            })
        }
        $receiptPath = Join-Path $workspace 'quality-receipt.json'
        $receipt | ConvertTo-Json -Depth 12 |
            Set-Content -LiteralPath $receiptPath

        $overlapping = Invoke-QualityGrader -Workspace $workspace `
            -CaseId line-scoped-prohibition -ExpectationsPath $metadata
        $overlapping.ExitCode | Should -Not -Be 0
        $overlapping.Output | Should -Match 'line-scoped.*protected validation'

        $receipt.findings[0].evidence.quote = $lines[3]
        $receipt.findings[0].evidence.startLine = 4
        $receipt.findings[0].evidence.endLine = 4
        $receipt.findings[0].evidence.endColumn = $lines[3].Length
        $receipt | ConvertTo-Json -Depth 12 |
            Set-Content -LiteralPath $receiptPath

        $nonOverlapping = Invoke-QualityGrader -Workspace $workspace `
            -CaseId line-scoped-prohibition -ExpectationsPath $metadata
        $nonOverlapping.ExitCode | Should -Be 0 -Because $nonOverlapping.Output
    }

    It 'inherits an omitted anchor sourcePath from checked-in case metadata' {
        $workspace = New-QualityWorkspace
        $expectationsPath = Join-Path $script:Repository `
            'evals\ss-doc-complexity-audit\grader-metadata\quality-expectations.json'
        $expectations = Get-Content -LiteralPath $expectationsPath -Raw |
            ConvertFrom-Json
        $case = $expectations.cases.'lossless-bloat'
        $metadata = Join-Path $workspace 'expectations.json'
        @{
            schemaVersion = 1
            cases = @{ 'lossless-bloat' = $case }
        } | ConvertTo-Json -Depth 12 |
            Set-Content -LiteralPath $metadata -Encoding utf8
        Copy-Item -LiteralPath (Join-Path $script:Repository `
            'evals\ss-doc-complexity-audit\fixtures\synthetic\lossless-bloat\document.md') `
            -Destination (Join-Path $workspace 'document.md')
        $span = $case.acceptableEvidenceSpans[0]
        @{
            semanticReviewCompleted = $true
            verdict = 'targeted-edits-needed'
            humanConfirmedRejection = $false
            findings = @(@{
                findingId = 'lossless-rewrite'
                axis = 'concision'
                summary = 'Remove duplicated validation ordering.'
                readerConsequence = 'A reader spends effort on repeated ordering cues.'
                evidence = @{
                    sourcePath = 'document.md'
                    quote = $span.quote
                    startLine = $span.startLine
                    endLine = $span.endLine
                    startColumn = $span.startColumn
                    endColumn = $span.endColumn
                }
                proposedRewrite = 'The coordinator must validate the report before publishing it to the selected review destination.'
                preservedClaims = @(
                    'The coordinator validates the report before publication.',
                    'Publication targets the selected review destination.'
                )
                actionable = $true
                dismissed = $false
            })
        } | ConvertTo-Json -Depth 12 |
            Set-Content -LiteralPath (Join-Path $workspace 'quality-receipt.json')

        $result = Invoke-QualityGrader -Workspace $workspace `
            -CaseId lossless-bloat -ExpectationsPath $metadata

        $result.ExitCode | Should -Be 0 -Because $result.Output
    }

    It 'does not match disjoint column spans on the same line' {
        $workspace = New-QualityWorkspace
        $text = 'Alpha beta. Gamma delta.'
        $text | Set-Content -LiteralPath (Join-Path $workspace 'document.md')
        $metadata = Write-QualityMetadata -Workspace $workspace `
            -CaseId disjoint-columns -Axes readerEffort -AcceptableSpans @(@{
                axis = 'readerEffort'
                sourcePath = 'document.md'
                startLine = 1
                endLine = 1
                startColumn = 13
                endColumn = 24
            })
        @{
            semanticReviewCompleted = $true
            verdict = 'targeted-edits-needed'
            humanConfirmedRejection = $false
            findings = @(@{
                findingId = 'first-span'
                axis = 'readerEffort'
                summary = 'Clarify the first statement.'
                readerConsequence = 'A reader could infer the wrong condition.'
                evidence = @{
                    sourcePath = 'document.md'
                    quote = 'Alpha beta.'
                    startLine = 1
                    endLine = 1
                    startColumn = 1
                    endColumn = 11
                }
                actionable = $true
                dismissed = $false
            })
        } | ConvertTo-Json -Depth 12 |
            Set-Content -LiteralPath (Join-Path $workspace 'quality-receipt.json')

        $result = Invoke-QualityGrader -Workspace $workspace `
            -CaseId disjoint-columns -ExpectationsPath $metadata

        $result.ExitCode | Should -Not -Be 0
        $result.Output | Should -Match 'No active finding cites a verified expected'
    }

    It 'reports malformed scoped evidence coordinates without throwing' {
        $workspace = New-QualityWorkspace
        $quote = 'The coordinator validates the report.'
        $quote | Set-Content -LiteralPath (Join-Path $workspace 'document.md')
        $metadata = Write-QualityMetadata -Workspace $workspace `
            -CaseId malformed-scoped-coordinate -Axes @() -ProhibitedFindings @(@{
                axis = 'readerEffort'
                startLine = 1
                endLine = 1
                description = 'Do not report the protected passage.'
            })
        @{
            semanticReviewCompleted = $true
            verdict = 'targeted-edits-needed'
            humanConfirmedRejection = $false
            findings = @(@{
                findingId = 'malformed-coordinate'
                axis = 'readerEffort'
                summary = 'Clarify the report scope.'
                readerConsequence = 'A reader could validate a different report.'
                evidence = @{
                    sourcePath = 'document.md'
                    quote = $quote
                    startLine = 'bad'
                    endLine = 1
                    startColumn = 1
                    endColumn = $quote.Length
                }
                actionable = $true
                dismissed = $false
            })
        } | ConvertTo-Json -Depth 12 |
            Set-Content -LiteralPath (Join-Path $workspace 'quality-receipt.json')

        $result = Invoke-QualityGrader -Workspace $workspace `
            -CaseId malformed-scoped-coordinate -ExpectationsPath $metadata

        $result.ExitCode | Should -Not -Be 0
        $result.Output | Should -Match "findings\[0\]\.evidence has non-integer 'startLine'"
        $result.Output | Should -Not -Match 'Cannot convert value "bad"'
    }

    It 'rejects baseline evidence in a regression-free directional case' {
        $workspace = New-QualityWorkspace
        $headQuote = 'The coordinator validates requests.'
        $baselineQuote = 'The worker validates requests.'
        $headQuote | Set-Content -LiteralPath (Join-Path $workspace 'document.md')
        $baselineQuote | Set-Content -LiteralPath (Join-Path $workspace 'baseline.md')
        $metadata = Write-QualityMetadata -Workspace $workspace `
            -CaseId regression-free-head -Axes @() -ProhibitedFindings @()
        $metadataRecord = Get-Content -LiteralPath $metadata -Raw | ConvertFrom-Json
        $metadataRecord.cases.'regression-free-head' | Add-Member `
            -MemberType NoteProperty -Name qualityLabel -Value 'regression-free-check'
        $metadataRecord | ConvertTo-Json -Depth 12 |
            Set-Content -LiteralPath $metadata -Encoding utf8
        $receipt = @{
            semanticReviewCompleted = $true
            verdict = 'targeted-edits-needed'
            humanConfirmedRejection = $false
            findings = @(@{
                findingId = 'secondary-finding'
                axis = 'readerEffort'
                summary = 'Name the validation actor.'
                readerConsequence = 'A reader could identify the wrong actor.'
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
        }
        $receiptPath = Join-Path $workspace 'quality-receipt.json'
        $receipt | ConvertTo-Json -Depth 12 |
            Set-Content -LiteralPath $receiptPath

        $baselineResult = Invoke-QualityGrader -Workspace $workspace `
            -CaseId regression-free-head -ExpectationsPath $metadata
        $baselineResult.ExitCode | Should -Not -Be 0
        $baselineResult.Output | Should -Match 'baseline\.md.*expected source.*document\.md'

        $receipt.findings[0].evidence.sourcePath = 'document.md'
        $receipt.findings[0].evidence.quote = $headQuote
        $receipt.findings[0].evidence.endColumn = $headQuote.Length
        $receipt | ConvertTo-Json -Depth 12 |
            Set-Content -LiteralPath $receiptPath

        $headResult = Invoke-QualityGrader -Workspace $workspace `
            -CaseId regression-free-head -ExpectationsPath $metadata
        $headResult.ExitCode | Should -Be 0 -Because $headResult.Output
    }

    It 'rejects targeted edits verdict without active actionable findings' {
        $workspace = New-QualityWorkspace
        $expectationsPath = Join-Path $script:Repository `
            'evals\ss-doc-complexity-audit\grader-metadata\quality-expectations.json'
        $expectations = Get-Content -LiteralPath $expectationsPath -Raw |
            ConvertFrom-Json
        $metadata = Join-Path $workspace 'expectations.json'
        @{
            schemaVersion = 1
            cases = @{
                'blind-arty-design-v2' = $expectations.cases.'blind-arty-design-v2'
            }
        } | ConvertTo-Json -Depth 12 |
            Set-Content -LiteralPath $metadata -Encoding utf8
        @{
            semanticReviewCompleted = $true
            verdict = 'targeted-edits-needed'
            humanConfirmedRejection = $false
            findings = @()
        } | ConvertTo-Json |
            Set-Content -LiteralPath (Join-Path $workspace 'quality-receipt.json')

        $result = Invoke-QualityGrader -Workspace $workspace `
            -CaseId blind-arty-design-v2 -ExpectationsPath $metadata

        $result.ExitCode | Should -Not -Be 0
        $result.Output | Should -Match "requires at least one active actionable finding"
    }

    It 'rejects empty supporting evidence object without throwing' {
        $workspace = New-QualityWorkspace
        $quote = 'The coordinator validates the report.'
        $quote | Set-Content -LiteralPath (Join-Path $workspace 'document.md')
        $metadata = Write-QualityMetadata -Workspace $workspace `
            -CaseId empty-supporting-evidence -Axes readerEffort
        @{
            semanticReviewCompleted = $true
            verdict = 'targeted-edits-needed'
            humanConfirmedRejection = $false
            findings = @(@{
                findingId = 'empty-support'
                axis = 'readerEffort'
                summary = 'Clarify validation scope.'
                readerConsequence = 'A reader could validate the wrong report.'
                evidence = @{
                    sourcePath = 'document.md'
                    quote = $quote
                    startLine = 1
                    endLine = 1
                    startColumn = 1
                    endColumn = $quote.Length
                }
                supportingEvidence = @(@{})
                actionable = $true
                dismissed = $false
            })
        } | ConvertTo-Json -Depth 12 |
            Set-Content -LiteralPath (Join-Path $workspace 'quality-receipt.json')

        $result = Invoke-QualityGrader -Workspace $workspace `
            -CaseId empty-supporting-evidence -ExpectationsPath $metadata

        $result.ExitCode | Should -Not -Be 0
        $result.Output | Should -Match 'Supporting evidence must contain exactly'
        $result.Output | Should -Not -Match "property 'Name' cannot be found"
    }
}
