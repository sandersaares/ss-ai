#Requires -Version 7.6

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $true

BeforeAll {
    Set-StrictMode -Version Latest
    $ErrorActionPreference = 'Stop'
    $PSNativeCommandUseErrorActionPreference = $true

    $script:Workspaces = [Collections.Generic.List[string]]::new()

    # Creates the complete native-audit transaction under the OS temp root.
    # The production CLI therefore cannot mutate the repository during Pester.
    function New-NativeAuditWorkspace {
        [CmdletBinding(PositionalBinding = $false)]
        param()

        $path = Join-Path ([IO.Path]::GetTempPath()) `
            ('ss-doc-audit-native-' + [Guid]::NewGuid().ToString('N'))
        $null = New-Item -ItemType Directory -Path $path
        $script:Workspaces.Add($path)
        return $path
    }

    # Creates immutable Git endpoints without changing the checkout under test.
    function New-NativeAuditRepository {
        [CmdletBinding(PositionalBinding = $false)]
        param([Parameter(Mandatory)] [string] $Workspace)

        $repository = Join-Path $Workspace 'repository'
        $null = New-Item -ItemType Directory -Path $repository
        git -C $repository init --quiet
        git -C $repository config user.email test@example.com
        git -C $repository config user.name 'Test User'
        return $repository
    }
}

Describe 'ss-ai doc-audit native command' {
    AfterEach {
        foreach ($path in @($script:Workspaces)) {
            if (Test-Path -LiteralPath $path) {
                Remove-Item -LiteralPath $path -Recurse -Force
            }

        }
        $script:Workspaces.Clear()
    }

    It 'executes the complete local audit lifecycle' {
        $workspace = New-NativeAuditWorkspace
        $state = Join-Path $workspace 'state'
        $document = Join-Path $workspace 'document.md'
        'The worker validates reports.' |
            Set-Content -LiteralPath $document -Encoding utf8

        $initialize = & ss-ai doc-audit initialize `
            --state-directory $state `
            --file $document `
            --label guide.md
        $LASTEXITCODE | Should -Be 0
        ($initialize | ConvertFrom-Json).stateVersion | Should -Be 3

        $findingsPath = Join-Path $workspace 'findings.json'
        $quote = 'The worker validates reports.'
        @{
            schemaVersion = 1
            semanticReviewCompleted = $true
            checksRun = @('hidden-actor')
            findings = @(@{
                findingId = 'actor-1'
                axis = 'readerEffort'
                checkId = 'hidden-actor'
                summary = 'Name the actor consistently.'
                readerConsequence = 'The reader cannot identify the intended actor.'
                evidence = @{
                    sourcePath = 'guide.md'
                    quote = $quote
                    startLine = 1
                    endLine = 1
                    startColumn = 1
                    endColumn = $quote.Length
                }
                actionable = $true
                rejectionLevel = $false
            })
        } | ConvertTo-Json -Depth 12 |
            Set-Content -LiteralPath $findingsPath -Encoding utf8
        & ss-ai doc-audit validate-findings `
            --state-directory $state `
            --findings-path $findingsPath `
            --semantic-review-completed
        $LASTEXITCODE | Should -Be 0

        $feedbackPath = Join-Path $workspace 'feedback.json'
        @{
            findingId = 'actor-1'
            disposition = 'kept'
            rationale = 'The actor change is material.'
        } | ConvertTo-Json |
            Set-Content -LiteralPath $feedbackPath -Encoding utf8
        & ss-ai doc-audit record-feedback `
            --state-directory $state `
            --feedback-path $feedbackPath
        $LASTEXITCODE | Should -Be 0
        $persistedState = Get-Content -LiteralPath (
            Join-Path $state 'audit-state.json'
        ) -Raw | ConvertFrom-Json
        $persistedState.feedback.Count | Should -Be 1
        $persistedState.feedback[0].disposition | Should -BeExactly 'kept'
        @($persistedState.checksRun) | Should -Be @('hidden-actor')

        $reportPath = Join-Path $workspace 'report.md'
        & ss-ai doc-audit render-report `
            --state-directory $state `
            --output-path $reportPath
        $LASTEXITCODE | Should -Be 0
        Get-Content -LiteralPath $reportPath -Raw |
            Should -Match 'Targeted edits needed'
        Get-Content -LiteralPath $reportPath -Raw |
            Should -Match 'Checks run: hidden-actor'
    }

    It 'declares the state and feedback schemas without silent compatibility' {
        $repositoryRoot = (Resolve-Path (
            Join-Path $PSScriptRoot '..\..'
        )).Path
        $stateSchema = Get-Content -LiteralPath (
            Join-Path $repositoryRoot `
                'skills\ss-doc-complexity-audit\schemas\audit-state.schema.json'
        ) -Raw | ConvertFrom-Json
        $feedbackSchema = Get-Content -LiteralPath (
            Join-Path $repositoryRoot `
                'skills\ss-doc-complexity-audit\schemas\feedback.schema.json'
        ) -Raw | ConvertFrom-Json

        $stateSchema.properties.stateVersion.const | Should -Be 3
        $stateSchema.required | Should -Contain 'supportingSources'
        $stateSchema.required | Should -Contain 'checksRun'
        $stateSchema.properties.checksRun.items.enum |
            Should -Contain 'hidden-actor'
        $stateSchema.required | Should -Not -Contain 'checks'
        $stateSchema.required | Should -Not -Contain 'metrics'
        $stateSchema.required | Should -Not -Contain 'triggers'
        $stateSchema.required | Should -Not -Contain 'mechanicalStatus'
        $stateSchema.properties.readingUnits.items.'$ref' |
            Should -BeExactly '#/$defs/ReadingUnit'
        $stateSchema.'$defs'.ReadingUnit.required |
            Should -Contain 'touchedScopes'
        $feedbackSchema.'$defs'.Finding.properties.dismissed.const | Should -BeFalse
        @($feedbackSchema.'$defs'.Finding.properties.humanConfirmedRejection.oneOf |
            Where-Object { $_.PSObject.Properties.Name -contains 'type' } |
            ForEach-Object { $_.type }) |
            Should -Contain 'null'
        $feedbackSchema.'$defs'.EvidenceSpan.oneOf.Count | Should -Be 2
    }

    It 'initializes PR mode from a provider record' {
        $workspace = New-NativeAuditWorkspace
        $repository = New-NativeAuditRepository -Workspace $workspace
        git -C $repository remote add origin `
            'https://github.com/example/documentation.git'
        'Initial content.' |
            Set-Content -LiteralPath (Join-Path $repository 'guide.md') -Encoding utf8
        git -C $repository add guide.md
        git -C $repository commit --quiet -m initial
        $base = git -C $repository rev-parse HEAD
        'Updated content.' |
            Set-Content -LiteralPath (Join-Path $repository 'guide.md') -Encoding utf8
        git -C $repository add guide.md
        git -C $repository commit --quiet -m update
        $head = git -C $repository rev-parse HEAD
        $providerRecord = Join-Path $workspace 'provider.json'
        @{
            url = 'https://github.com/example/documentation/pull/42'
            number = 42
            baseRefOid = $base
            headRefOid = $head
            baseRefName = 'main'
            headRefName = 'docs'
        } | ConvertTo-Json |
            Set-Content -LiteralPath $providerRecord -Encoding utf8
        $state = Join-Path $workspace 'state'

        $receipt = & ss-ai doc-audit initialize `
            --state-directory $state `
            --repository-path $repository `
            --pr-url 'https://github.com/example/documentation/pull/42' `
            --provider-record-path $providerRecord |
            ConvertFrom-Json

        $LASTEXITCODE | Should -Be 0
        $receipt.stateVersion | Should -Be 3
        $receipt.readingUnitCount | Should -Be 1
        $receipt.semanticReviewRequired | Should -BeTrue
        $receipt.provider | Should -BeExactly 'gitHub'
        $receipt.baseRefName | Should -BeExactly 'main'
        $receipt.headRefName | Should -BeExactly 'docs'
    }

    It 'renders a zero-document-change Git comparison without semantic review' {
        $workspace = New-NativeAuditWorkspace
        $repository = New-NativeAuditRepository -Workspace $workspace
        'console.log("one");' |
            Set-Content -LiteralPath (Join-Path $repository 'index.js') -Encoding utf8
        git -C $repository add index.js
        git -C $repository commit --quiet -m initial
        $base = git -C $repository rev-parse HEAD
        'console.log("two");' |
            Set-Content -LiteralPath (Join-Path $repository 'index.js') -Encoding utf8
        git -C $repository add index.js
        git -C $repository commit --quiet -m update
        $head = git -C $repository rev-parse HEAD
        $state = Join-Path $workspace 'state'

        $initialize = & ss-ai doc-audit initialize `
            --state-directory $state `
            --repository-path $repository `
            --base $base `
            --head $head `
            --comparison exact |
            ConvertFrom-Json
        $LASTEXITCODE | Should -Be 0
        $initialize.readingUnitCount | Should -Be 0
        $initialize.semanticReviewRequired | Should -BeFalse

        $rendered = & ss-ai doc-audit render-report `
            --state-directory $state |
            ConvertFrom-Json
        $LASTEXITCODE | Should -Be 0
        $rendered.report | Should -Match 'No documentation changes in scope\.'
    }

    It 'rejects primary evidence outside touched scopes and accepts supporting evidence there' {
        $workspace = New-NativeAuditWorkspace
        $repository = New-NativeAuditRepository -Workspace $workspace
        $documentPath = Join-Path $repository 'guide.md'
        "# Touched`nThe old operation must run.`n`n# Context`nThe worker validates reports." |
            Set-Content -LiteralPath $documentPath -Encoding utf8
        git -C $repository add guide.md
        git -C $repository commit --quiet -m initial
        $base = git -C $repository rev-parse HEAD
        "# Touched`nThe new operation must run.`n`n# Context`nThe worker validates reports." |
            Set-Content -LiteralPath $documentPath -Encoding utf8
        git -C $repository add guide.md
        git -C $repository commit --quiet -m update
        $head = git -C $repository rev-parse HEAD
        $state = Join-Path $workspace 'state'
        & ss-ai doc-audit initialize `
            --state-directory $state `
            --repository-path $repository `
            --base $base `
            --head $head `
            --comparison exact
        $LASTEXITCODE | Should -Be 0

        $contextQuote = 'The worker validates reports.'
        $primaryPath = Join-Path $workspace 'primary.json'
        @{
            schemaVersion = 1
            semanticReviewCompleted = $true
            checksRun = @('hidden-actor')
            findings = @(@{
                findingId = 'outside'
                axis = 'readerEffort'
                checkId = 'hidden-actor'
                summary = 'Name the actor.'
                readerConsequence = 'The reader cannot identify the actor.'
                evidence = @{
                    sourcePath = 'guide.md'
                    quote = $contextQuote
                    startLine = 5
                    endLine = 5
                    startColumn = 1
                    endColumn = $contextQuote.Length
                }
            })
        } | ConvertTo-Json -Depth 12 |
            Set-Content -LiteralPath $primaryPath -Encoding utf8
        $oldNative = $PSNativeCommandUseErrorActionPreference
        try {
            $PSNativeCommandUseErrorActionPreference = $false
            $primaryOutput = & ss-ai doc-audit validate-findings `
                --state-directory $state `
                --findings-path $primaryPath `
                --semantic-review-completed 2>&1
            $primaryExit = $LASTEXITCODE
        } finally {
            $PSNativeCommandUseErrorActionPreference = $oldNative
        }
        $primaryExit | Should -Not -Be 0
        ($primaryOutput | Out-String) | Should -Match 'in-scope range'

        $supportingState = Join-Path $workspace 'supporting-state'
        & ss-ai doc-audit initialize `
            --state-directory $supportingState `
            --repository-path $repository `
            --base $base `
            --head $head `
            --comparison exact
        $LASTEXITCODE | Should -Be 0
        $primaryQuote = 'The new operation must run.'
        $supportingPath = Join-Path $workspace 'supporting.json'
        @{
            schemaVersion = 1
            semanticReviewCompleted = $true
            checksRun = @('factual-contradiction')
            findings = @(@{
                findingId = 'supported'
                axis = 'accuracy'
                checkId = 'factual-contradiction'
                summary = 'Clarify the operation and worker responsibility.'
                readerConsequence = 'The reader could infer contradictory responsibilities.'
                evidence = @{
                    sourcePath = 'guide.md'
                    quote = $primaryQuote
                    startLine = 2
                    endLine = 2
                    startColumn = 1
                    endColumn = $primaryQuote.Length
                }
                supportingEvidence = @(@{
                    sourcePath = 'guide.md'
                    quote = $contextQuote
                    startLine = 5
                    endLine = 5
                    startColumn = 1
                    endColumn = $contextQuote.Length
                })
            })
        } | ConvertTo-Json -Depth 12 |
            Set-Content -LiteralPath $supportingPath -Encoding utf8

        & ss-ai doc-audit validate-findings `
            --state-directory $supportingState `
            --findings-path $supportingPath `
            --semantic-review-completed
        $LASTEXITCODE | Should -Be 0
    }
}
