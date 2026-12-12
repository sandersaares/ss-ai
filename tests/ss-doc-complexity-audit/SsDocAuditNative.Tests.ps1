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
        $baseline = Join-Path $workspace 'baseline.md'
        $document = Join-Path $workspace 'document.md'
        'The coordinator validates reports.' |
            Set-Content -LiteralPath $baseline -Encoding utf8
        'The worker validates reports.' |
            Set-Content -LiteralPath $document -Encoding utf8

        $initialize = & ss-ai doc-audit initialize `
            --state-directory $state `
            --file $document `
            --baseline-file $baseline `
            --label guide.md
        $LASTEXITCODE | Should -Be 0
        ($initialize | ConvertFrom-Json).stateVersion | Should -Be 2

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

        $reportPath = Join-Path $workspace 'report.md'
        & ss-ai doc-audit render-report `
            --state-directory $state `
            --output-path $reportPath
        $LASTEXITCODE | Should -Be 0
        Get-Content -LiteralPath $reportPath -Raw |
            Should -Match 'Targeted edits needed'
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

        $stateSchema.properties.stateVersion.const | Should -Be 2
        $stateSchema.required | Should -Contain 'supportingSources'
        $feedbackSchema.'$defs'.Finding.properties.dismissed.const | Should -BeFalse
        @($feedbackSchema.'$defs'.Finding.properties.humanConfirmedRejection.oneOf |
            Where-Object { $_.PSObject.Properties.Name -contains 'type' } |
            ForEach-Object { $_.type }) |
            Should -Contain 'null'
        $feedbackSchema.'$defs'.EvidenceSpan.oneOf.Count | Should -Be 2
    }
}
