#Requires -Version 7.6

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $true

Describe 'Preflight performs no write' {
    Describe 'Native publication approval authority' {
        BeforeAll {
            $script:NativePublication = (Get-Command ss-ai -CommandType Application -ErrorAction Stop | Select-Object -First 1).Source
            $script:NativePublicationRoot = Join-Path $PSScriptRoot ('.publication-native-' + [guid]::NewGuid().ToString('N'))
            [void] [IO.Directory]::CreateDirectory($script:NativePublicationRoot)
            $script:NativePublicationPath = Join-Path $script:NativePublicationRoot 'no-provider-programs'
            [void] [IO.Directory]::CreateDirectory($script:NativePublicationPath)

            # Isolate PATH so neither a provider CLI nor Git can be launched by the native command.
            function Invoke-NativeApprovalPreflight {
                param(
                    [string] $Provider,
                    [bool] $SelfAuthored,
                    [bool] $Approve = $true,
                    [scriptblock] $Mutation,
                    [AllowEmptyString()] [string] $DiagnosticsText = '{}',
                    [switch] $OmitDiagnostics,
                    [scriptblock] $PriorMutation
                )

                $fixtureRoot = Join-Path $PSScriptRoot 'fixtures/ss-review-native-capture'
                $capture = ConvertFrom-Json -InputObject (
                    [IO.File]::ReadAllText((Join-Path $fixtureRoot "$Provider-expected.json"))
                ) -AsHashtable -DateKind String
                $parity = ConvertFrom-Json -InputObject (
                    [IO.File]::ReadAllText((Join-Path $fixtureRoot "$Provider-refresh-parity.json"))
                ) -AsHashtable -DateKind String
                $capture.pullRequest.isAuthoredBySelf = $SelfAuthored
                $directory = Join-Path $script:NativePublicationRoot ([guid]::NewGuid().ToString('N'))
                [void] [IO.Directory]::CreateDirectory($directory)
                $capturePath = Join-Path $directory 'capture.json'
                $approvedPath = Join-Path $directory 'approved.json'
                $approvalPath = Join-Path $directory 'approval.json'
                $diagnosticsPath = Join-Path $directory 'diagnostics.json'
                $outputPath = Join-Path $directory 'output'
                $findings = if ($Approve) { @() } else {
                    @([ordered]@{
                        schemaVersion = 1
                        id = 'F'
                        sourceFindingIds = @('F')
                        origin = 'reviewer'
                        title = 'Finding'
                        description = 'Problem'
                        reasoning = 'Reason'
                        consequence = 'Impact'
                        recommendedAction = 'Fix'
                        anchor = [ordered]@{ kind = 'file'; path = 'src/lib.rs' }
                    })
                }
                $approvedTarget = ConvertFrom-Json -AsHashtable -DateKind String -InputObject (
                    ConvertTo-Json -InputObject $capture.target -Depth 100 -Compress
                )
                $approved = [ordered]@{
                    schemaVersion = 2
                    target = $approvedTarget
                    reviewedSourceCommit = $capture.pullRequest.reviewedSourceCommit
                    reviewedMergeBaseCommit = $capture.pullRequest.reviewedMergeBaseCommit
                    reviewedContextHash = $parity.baselineEvidenceHash
                    findings = @($findings)
                }
                $approval = [ordered]@{
                    schemaVersion = 1
                    pullRequestUrl = $capture.pullRequestUrl
                    approveMerge = $Approve
                    approvedSourceCommit = $capture.pullRequest.reviewedSourceCommit
                }
                if ($null -ne $Mutation) { & $Mutation $capture $approved $approval }
                foreach ($entry in @(
                    @{ Path = $capturePath; Value = $capture }
                    @{ Path = $approvedPath; Value = $approved }
                    @{ Path = $approvalPath; Value = $approval }
                )) {
                    [IO.File]::WriteAllText(
                        $entry.Path, (ConvertTo-Json -InputObject $entry.Value -Depth 100 -Compress),
                        [Text.UTF8Encoding]::new($false)
                    )
                }
                if (-not $OmitDiagnostics) {
                    [IO.File]::WriteAllText($diagnosticsPath, $DiagnosticsText, [Text.UTF8Encoding]::new($false))
                }
                $resultPath = Join-Path $outputPath 'publication-result.json'
                $priorText = $null
                if ($null -ne $PriorMutation) {
                    [void] [IO.Directory]::CreateDirectory($outputPath)
                    $operation = {
                        param($name, $outcome)
                        [ordered]@{
                            operation = $name; findingId = $null; outcome = $outcome
                            anchor = $null; wasDowngraded = $false
                            threadId = $null; commentId = $null; message = $null
                        }
                    }
                    $priorTarget = ConvertFrom-Json -AsHashtable -DateKind String -InputObject (
                        ConvertTo-Json -InputObject $capture.target -Depth 100 -Compress
                    )
                    $operations = @(
                        (& $operation 'startReview' 'failed')
                        (& $operation 'verifyFindings' 'pending')
                        (& $operation 'completeReview' 'pending')
                    )
                    $batch = [ordered]@{
                        batchIndex = 0; totalBatches = 1; findingIds = @()
                        batchBody = 'summary'; approve = $false; status = 'failed'
                        reviewId = $null; reviewUrl = $null
                        draftDiscarded = $false; draftDiscardKind = $null
                        draftDiscardMessage = $null
                        everAmbiguousSubmit = $false; submitAttempts = @()
                        operations = $operations
                        preCompletionVerification = $null; verification = $null
                        platform = $priorTarget.platform
                    }
                    $prior = [ordered]@{
                        schemaVersion = 4; target = $priorTarget; platform = $priorTarget.platform
                        startedUtc = '2026-01-01T00:00:00Z'; pullRequestUrl = $capture.pullRequestUrl
                        sourceCommit = $capture.pullRequest.reviewedSourceCommit
                        mergeBaseCommit = $capture.pullRequest.reviewedMergeBaseCommit
                        reviewedSourceCommit = $capture.pullRequest.reviewedSourceCommit
                        reviewedMergeBaseCommit = $capture.pullRequest.reviewedMergeBaseCommit
                        publicationIntentDigest = '0' * 64
                        status = 'failed'; inFlight = $null; reviewId = $null; reviewUrl = $null
                        batchCount = 1; completedBatchCount = 0
                        batches = @($batch); followUpOperations = @()
                        draftDiscarded = $false; draftDiscardKind = $null
                        draftDiscardMessage = $null; message = $null
                        preCompletionVerification = $null; verification = $null
                        operations = $operations
                    }
                    & $PriorMutation $prior
                    $priorText = ConvertTo-Json -InputObject $prior -Depth 100 -Compress
                    [IO.File]::WriteAllText($resultPath, $priorText, [Text.UTF8Encoding]::new($false))
                }
                $start = [Diagnostics.ProcessStartInfo]::new($script:NativePublication)
                $start.UseShellExecute = $false
                $start.RedirectStandardOutput = $true
                $start.RedirectStandardError = $true
                $start.StandardOutputEncoding = [Text.UTF8Encoding]::new($false)
                $start.StandardErrorEncoding = [Text.UTF8Encoding]::new($false)
                $start.Environment['PATH'] = $script:NativePublicationPath
                foreach ($argument in @(
                    'review', 'publish-final-review',
                    '--approved-findings-path', $approvedPath, '--context-path', $capturePath,
                    '--merge-approval-path', $approvalPath, '--cache-diagnostics-path', $diagnosticsPath,
                    '--repository-path', $directory, '--output-directory', $outputPath
                )) {
                    $start.ArgumentList.Add($argument)
                }
                $process = [Diagnostics.Process]::Start($start)
                try {
                    $stdout = $process.StandardOutput.ReadToEndAsync()
                    $stderr = $process.StandardError.ReadToEndAsync()
                    $process.WaitForExit()
                    return @{
                        ExitCode = $process.ExitCode
                        Output = $stdout.GetAwaiter().GetResult()
                        Error = $stderr.GetAwaiter().GetResult()
                        ResultPath = $resultPath
                        PriorText = $priorText
                    }
                } finally {
                    $process.Dispose()
                }
            }
        }

        AfterAll {
            if ([IO.Directory]::Exists($script:NativePublicationRoot)) {
                [IO.Directory]::Delete($script:NativePublicationRoot, $true)
            }
        }

        It 'refuses a self-authored <Provider> pull request before provider access' -ForEach @(
            @{ Provider = 'github' }
            @{ Provider = 'azure-devops' }
        ) {
            $result = Invoke-NativeApprovalPreflight -Provider $Provider -SelfAuthored $true
            $result.ExitCode | Should -Not -Be 0
            $result.Error | Should -Match '^invalidInput: '
            $result.Output | Should -BeNullOrEmpty
            [IO.File]::Exists($result.ResultPath) | Should -BeFalse
        }

        It 'allows approval of a <Provider> pull request authored by another account through the local authority gate' -ForEach @(
            @{ Provider = 'github' }
            @{ Provider = 'azure-devops' }
        ) {
            $result = Invoke-NativeApprovalPreflight -Provider $Provider -SelfAuthored $false
            $result.ExitCode | Should -Not -Be 0
            $result.Error | Should -Match '^service: '
            [IO.File]::Exists($result.ResultPath) | Should -BeFalse
        }

        It 'allows review without approval for a self-authored <Provider> pull request' -ForEach @(
            @{ Provider = 'github' }
            @{ Provider = 'azure-devops' }
        ) {
            $result = Invoke-NativeApprovalPreflight -Provider $Provider -SelfAuthored $true -Approve $false
            $result.ExitCode | Should -Not -Be 0
            $result.Error | Should -Match '^service: '
            [IO.File]::Exists($result.ResultPath) | Should -BeFalse
        }

        It 'accepts case differences in matching GitHub coordinates' {
            $result = Invoke-NativeApprovalPreflight -Provider github -SelfAuthored $false -Approve $false -Mutation {
                param($capture, $approved, $approval)
                $capture.target.organization = 'OCTO'
                $approved.target.organization = 'OCTO'
                $capture.target.repository = 'Widget'
                $approved.target.repository = 'Widget'
            }
            $result.ExitCode | Should -Not -Be 0
            $result.Error | Should -Match '^service: '
            [IO.File]::Exists($result.ResultPath) | Should -BeFalse
        }

        It 'refuses <Case> locally without publishing' -ForEach @(
            @{
                Case = 'an unsupported approved schema'
                Mutation = { param($capture, $approved, $approval) $approved.schemaVersion = 99 }
            }
            @{
                Case = 'a working finding artifact instead of an approved set'
                Mutation = { param($capture, $approved, $approval) $approved.kind = 'consolidated' }
            }
            @{
                Case = 'an unknown approved-set field'
                Mutation = { param($capture, $approved, $approval) $approved.reviewedBy = 'somebody' }
            }
            @{
                Case = 'a missing reviewed source commit'
                Mutation = { param($capture, $approved, $approval) $approved.reviewedSourceCommit = '' }
            }
            @{
                Case = 'a capture without a usable authenticated identity'
                Mutation = {
                    param($capture, $approved, $approval)
                    $capture.authenticatedIdentity = @{ platform = 'gitHub' }
                }
            }
            @{
                Case = 'an approved set without a pull request target'
                Mutation = { param($capture, $approved, $approval) $approved.target = $null }
            }
            @{
                Case = 'duplicate finding identifiers'
                Mutation = {
                    param($capture, $approved, $approval)
                    $approved.findings += $approved.findings[0]
                }
            }
            @{
                Case = 'a finding without its recommended action'
                Mutation = {
                    param($capture, $approved, $approval)
                    [void] $approved.findings[0].Remove('recommendedAction')
                }
            }
            @{
                Case = 'an empty review without merge approval'
                Mutation = { param($capture, $approved, $approval) $approved.findings = @() }
            }
            @{
                Case = 'a merge decision bound to a different source commit'
                Mutation = {
                    param($capture, $approved, $approval)
                    $approval.approveMerge = $true
                    $approval.approvedSourceCommit = 'b' * 40
                }
            }
            @{
                Case = 'a string-valued merge decision'
                Mutation = { param($capture, $approved, $approval) $approval.approveMerge = 'false' }
            }
            @{
                Case = 'an approved set for a different pull request'
                Mutation = { param($capture, $approved, $approval) $approved.target.pullRequestId = 9 }
            }
            @{
                Case = 'captured discussion from a different repository'
                Mutation = { param($capture, $approved, $approval) $capture.target.repository = 'other' }
            }
            @{
                Case = 'a follow-up to a thread outside the capture'
                Mutation = {
                    param($capture, $approved, $approval)
                    $approved.findings[0]['followUp'] = @{ threadId = 'absent'; commentId = 'missing' }
                }
            }
        ) {
            $result = Invoke-NativeApprovalPreflight -Provider github -SelfAuthored $false -Approve $false -Mutation $Mutation
            $result.ExitCode | Should -Not -Be 0
            $result.Error | Should -Match '^invalidInput: '
            $result.Output | Should -BeNullOrEmpty
            @($result.Error.TrimEnd("`r", "`n") -split "`r?`n").Count | Should -Be 1
            [IO.File]::Exists($result.ResultPath) | Should -BeFalse
        }

        It 'refuses a <Case> diagnostics record without publishing' -ForEach @(
            @{ Case = 'missing'; Text = '{}'; Omit = $true }
            @{ Case = 'malformed'; Text = '{ not json'; Omit = $false }
            @{ Case = 'non-object'; Text = '[1,2,3]'; Omit = $false }
        ) {
            $result = Invoke-NativeApprovalPreflight -Provider github -SelfAuthored $false -Approve $false `
                -DiagnosticsText $Text -OmitDiagnostics:$Omit
            $result.ExitCode | Should -Not -Be 0
            $result.Error | Should -Match '^invalidInput: '
            $result.Output | Should -BeNullOrEmpty
            [IO.File]::Exists($result.ResultPath) | Should -BeFalse
        }

        It 'preserves a <Case> publication journal without contacting a provider' -ForEach @(
            @{
                Case = 'different-target'
                Mutation = { param($prior) $prior.target.pullRequestId = 8 }
                Category = 'invalidState'
            }
            @{
                Case = 'partially completed'
                Mutation = {
                    param($prior)
                    $prior.batches[0].operations[0].outcome = 'succeeded'
                    $prior.batches[0].status = 'inProgress'
                    $prior.batches[0].operations[0].receipt = @{
                        reviewId = 'review'; state = 'PENDING'
                    }
                    $prior.operations[0].outcome = 'succeeded'
                    $prior.operations[0].receipt = $prior.batches[0].operations[0].receipt
                }
                Category = 'ambiguousWrite'
            }
            @{
                Case = 'ambiguous'
                Mutation = {
                    param($prior)
                    $prior.batches[0].operations[0].outcome = 'ambiguous'
                    $prior.operations[0].outcome = 'ambiguous'
                }
                Category = 'ambiguousWrite'
            }
        ) {
            $result = Invoke-NativeApprovalPreflight -Provider github -SelfAuthored $false -Approve $false -PriorMutation $Mutation
            $result.ExitCode | Should -Not -Be 0
            $result.Error | Should -Match "^$([regex]::Escape($Category)): "
            $result.Output | Should -BeNullOrEmpty
            [IO.File]::ReadAllText($result.ResultPath) | Should -BeExactly $result.PriorText
        }

        It 'continues past a definitive failed start without replacing the prior journal' {
            $result = Invoke-NativeApprovalPreflight -Provider github -SelfAuthored $false -Approve $false `
                -PriorMutation { param($prior) }
            $result.ExitCode | Should -Not -Be 0
            $result.Error | Should -Match '^service: '
            [IO.File]::ReadAllText($result.ResultPath) | Should -BeExactly $result.PriorText
        }
    }

}
