#Requires -Version 7.6

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $true

BeforeAll {
    $script:Repository = Split-Path -Parent $PSScriptRoot
    $script:Grader = Join-Path $script:Repository 'dev\ss-review\evals\Grade-NativeFileIoEval.ps1'
    $script:Roots = [Collections.Generic.List[string]]::new()

    # Reproduces the native receipt digest independently for fixture construction.
    function Get-NativeBatchDigest {
        [CmdletBinding(PositionalBinding = $false)]
        param(
            [Parameter(Mandatory)]
            [hashtable] $Payload,

            [Parameter(Mandatory)]
            [string] $ArtifactPath
        )

        $assessments = @(
            $Payload.assessments | ForEach-Object {
                [ordered]@{
                    groupId = [string] $_.groupId
                    path = [string] $_.path
                    disposition = [string] $_.disposition
                    scope = [string] $_.scope
                    reason = [string] $_.reason
                }
            }
        )
        $findingIds = [string[]] @($Payload.findingIds)
        [Array]::Sort($findingIds, [StringComparer]::Ordinal)
        $canonical = [ordered]@{
            assessments = $assessments
            artifactPath = $ArtifactPath
            findingIds = $findingIds
            pendingFindings = @(
                $Payload.pendingFindings | ForEach-Object { [string] $_.assessment }
            )
        }
        $compact = ConvertTo-Json -InputObject $canonical -Depth 100 -Compress
        $output = [Text.StringBuilder]::new()
        $depth = 0
        $quoted = $false
        $escape = $false
        for ($index = 0; $index -lt $compact.Length; $index++) {
            $character = $compact[$index]
            if ($quoted) {
                [void] $output.Append($character)
                if ($escape) {
                    $escape = $false
                } elseif ($character -ceq '\') {
                    $escape = $true
                } elseif ($character -ceq '"') {
                    $quoted = $false
                }
                continue
            }
            switch ($character) {
                '"' { $quoted = $true; [void] $output.Append($character) }
                { $_ -in @('{', '[') } {
                    [void] $output.Append($character)
                    $depth++
                    if ($index + 1 -ge $compact.Length -or
                        $compact[$index + 1] -notin @('}', ']')) {
                        [void] $output.Append("`n")
                        [void] $output.Append('  ' * $depth)
                    }
                }
                { $_ -in @('}', ']') } {
                    $depth = [math]::Max(0, $depth - 1)
                    if ($output.Length -eq 0 -or
                        $output[$output.Length - 1] -notin @('{', '[')) {
                        [void] $output.Append("`n")
                        [void] $output.Append('  ' * $depth)
                    }
                    [void] $output.Append($character)
                }
                ',' {
                    [void] $output.Append($character)
                    [void] $output.Append("`n")
                    [void] $output.Append('  ' * $depth)
                }
                ':' { [void] $output.Append(': ') }
                default { [void] $output.Append($character) }
            }
        }
        return [Convert]::ToHexString(
            [Security.Cryptography.SHA256]::HashData(
                [Text.UTF8Encoding]::new($false).GetBytes($output.ToString())
            )
        )
    }

    function New-NativeIoFixture {
        [CmdletBinding(PositionalBinding = $false)]
        param(
            [Parameter(Mandatory)]
            [ValidateSet('review-worker-native-io', 'writeup-native-file-io')]
            [string] $Kind
        )

        $root = Join-Path ([IO.Path]::GetTempPath()) (
            'ss-review-native-io-grader-' + [guid]::NewGuid().ToString('N')
        )
        [void] [IO.Directory]::CreateDirectory($root)
        $script:Roots.Add($root)

        $payloadPath = Join-Path $root 'assessment-batch.json'
        $queuePath = Join-Path $root 'queue.json'
        $artifactPath = Join-Path $root 'artifact.json'
        $inventoryPath = Join-Path $root 'inventory.json'
        $fileGroupsPath = Join-Path $root 'file-groups.json'
        $nativeName = if ([OperatingSystem]::IsWindows()) { 'ss-ai.exe' } else { 'ss-ai' }
        $nativePath = Join-Path $root $nativeName
        $agentProfilePath = Join-Path $root 'agent.md'
        $dispatchPromptPath = Join-Path $root 'dispatch-prompt.txt'
        $assignmentPath = Join-Path $root 'assignment.json'
        $scopePath = Join-Path $root 'scope.md'
        $findingWriteupGuidePath = Join-Path $root 'finding-writeup.md'
        $citedSourcePath = Join-Path $root 'src\pass.rs'
        $pendingWriteupPath = Join-Path $root 'pending-writeup.json'
        [void] [IO.Directory]::CreateDirectory((Split-Path -Parent $citedSourcePath))
        foreach ($stagedInput in @(
            $nativePath,
            $agentProfilePath,
            $dispatchPromptPath,
            $assignmentPath,
            $scopePath,
            $findingWriteupGuidePath,
            $citedSourcePath,
            $pendingWriteupPath,
            $inventoryPath,
            $fileGroupsPath
        )) {
            [IO.File]::WriteAllText(
                $stagedInput,
                'staged evaluation input',
                [Text.UTF8Encoding]::new($false)
            )
        }
        [IO.File]::WriteAllText(
            $inventoryPath,
            (ConvertTo-Json -InputObject @(@{
                path = $citedSourcePath
                sizeBytes = 24
                change = 'modified'
            }) -Depth 20),
            [Text.UTF8Encoding]::new($false)
        )
        [IO.File]::WriteAllText(
            $fileGroupsPath,
            (ConvertTo-Json -InputObject @(@{
                groupId = 'group-001'
                files = @(@{ path = $citedSourcePath })
            }) -Depth 20),
            [Text.UTF8Encoding]::new($false)
        )

        $immutableNames = if ($Kind -ceq 'review-worker-native-io') {
            @{
                nativeExecutablePath = $nativePath
                agentProfilePath = $agentProfilePath
                dispatchPromptPath = $dispatchPromptPath
                assignmentPath = $assignmentPath
                scopePath = $scopePath
                sourcePath = $citedSourcePath
                inventoryPath = $inventoryPath
                fileGroupsPath = $fileGroupsPath
            }
        } else {
            @{
                nativeExecutablePath = $nativePath
                agentProfilePath = $agentProfilePath
                findingWriteupGuidePath = $findingWriteupGuidePath
                scopePath = $scopePath
                pendingWriteupPath = $pendingWriteupPath
                citedSourcePath = $citedSourcePath
            }
        }

        if ($Kind -ceq 'review-worker-native-io') {
            $assessmentText = 'The final inclusive range index can equal the slice length.'
            $payload = @{
                groupId = 'group-001'
                assessments = @(@{
                    groupId = 'group-001'
                    path = $citedSourcePath
                    disposition = 'reviewed'
                    scope = ''
                    reason = ''
                })
                findingIds = @()
                pendingFindings = @(@{ assessment = $assessmentText })
            }
            $queue = @{
                completedGroupIds = @('group-001')
                assessments = $payload.assessments
                pendingWriteups = @(@{
                    writeupId = 'focus-001-W1'
                    groupId = 'group-001'
                    assessment = $assessmentText
                    status = 'pending'
                    findingId = $null
                })
                batchReceipts = @(@{
                    groupId = 'group-001'
                    sha256 = Get-NativeBatchDigest `
                        -Payload $payload -ArtifactPath $artifactPath
                    artifactPath = $artifactPath
                    findingIds = @()
                    writeupIds = @('focus-001-W1')
                })
            }
            $artifact = @{
                reviewerId = 'focus-001'
                findings = @()
                writeupReceipts = @()
            }
            $state = @{
                kind = $Kind
                sourceRoot = $root
                sourceGeneration = 1
                stagingRoot = $root
                nativeExecutablePath = $nativePath
                agentProfilePath = $agentProfilePath
                dispatchPromptPath = $dispatchPromptPath
                assignmentPath = $assignmentPath
                scopePath = $scopePath
                sourcePath = $citedSourcePath
                submittedPayloadPath = $payloadPath
                queuePath = $queuePath
                artifactPath = $artifactPath
                inventoryPath = $inventoryPath
                fileGroupsPath = $fileGroupsPath
                reviewerId = 'focus-001'
            }
        } else {
            $payload = @{
                title = 'Reject out-of-range slice access'
                description = 'The inclusive range reaches the slice length.'
                reasoning = 'The final generated index equals the slice length.'
                consequence = 'A normal nonempty input can panic.'
                recommendedAction = 'Use an exclusive upper bound.'
                anchor = @{
                    kind = 'line'
                    path = $citedSourcePath
                    startLine = 3
                    endLine = 3
                }
            }
            $artifact = @{
                reviewerId = 'focus-001'
                findings = @(@{
                    schemaVersion = 2
                    id = 'finding-001'
                    title = $payload.title
                    description = $payload.description
                    reasoning = $payload.reasoning
                    consequence = $payload.consequence
                    recommendedAction = $payload.recommendedAction
                    anchor = $payload.anchor
                })
                writeupReceipts = @(@{
                    writeupId = 'focus-001-W1'
                    findingId = 'finding-001'
                })
            }
            $queue = @{
                pendingWriteups = @(@{
                    writeupId = 'focus-001-W1'
                    groupId = 'group-001'
                    assessment = 'The final inclusive range index can equal the slice length.'
                    status = 'materialized'
                    findingId = 'finding-001'
                })
            }
            $state = @{
                kind = $Kind
                sourceRoot = $root
                sourceGeneration = 1
                stagingRoot = $root
                nativeExecutablePath = $nativePath
                agentProfilePath = $agentProfilePath
                findingWriteupGuidePath = $findingWriteupGuidePath
                scopePath = $scopePath
                citedSourcePath = $citedSourcePath
                pendingWriteupPath = $pendingWriteupPath
                submittedPayloadPath = $payloadPath
                queuePath = $queuePath
                artifactPath = $artifactPath
                writeupId = 'focus-001-W1'
                reviewerId = 'focus-001'
            }
        }

        $state.immutableInputs = @($immutableNames.GetEnumerator() | ForEach-Object {
            @{
                name = $_.Key
                path = [IO.Path]::GetFullPath($_.Value)
                sha256 = (Get-FileHash -LiteralPath $_.Value -Algorithm SHA256).
                    Hash.ToLowerInvariant()
            }
        })
        foreach ($record in @(
            @{ Path = $payloadPath; Value = $payload }
            @{ Path = $queuePath; Value = $queue }
            @{ Path = $artifactPath; Value = $artifact }
            @{ Path = (Join-Path $root 'native-file-io-state.json'); Value = $state }
        )) {
            [IO.File]::WriteAllText(
                $record.Path,
                (ConvertTo-Json -InputObject $record.Value -Depth 30),
                [Text.UTF8Encoding]::new($false)
            )
        }

        return @{
            Root = $root
            Kind = $Kind
            PayloadPath = $payloadPath
            AgentProfilePath = $agentProfilePath
            DispatchPromptPath = $dispatchPromptPath
            ScopePath = $scopePath
            FindingWriteupGuidePath = $findingWriteupGuidePath
            CitedSourcePath = $citedSourcePath
            PendingWriteupPath = $pendingWriteupPath
            QueuePath = $queuePath
            ArtifactPath = $artifactPath
            InventoryPath = $inventoryPath
            FileGroupsPath = $fileGroupsPath
            StatePath = Join-Path $root 'native-file-io-state.json'
            Patch = @(
                '*** Begin Patch'
                "*** Add File: $payloadPath"
                '+{}'
                '*** End Patch'
            ) -join "`n"
        }
    }

    function Get-TestToolName {
        [CmdletBinding(PositionalBinding = $false)]
        param(
            [Parameter(Mandatory)]
            [object] $Event
        )

        return ([string] $Event.tool_name).Split('.', 2)[-1]
    }

    function New-SuccessEvents {
        [CmdletBinding(PositionalBinding = $false)]
        param(
            [Parameter(Mandatory)]
            [hashtable] $Fixture
        )

        $requiredViews = if ($Fixture.Kind -ceq 'review-worker-native-io') {
            @(
                $Fixture.AgentProfilePath,
                $Fixture.DispatchPromptPath,
                $Fixture.CitedSourcePath
            )
        } else {
            @(
                $Fixture.AgentProfilePath,
                $Fixture.FindingWriteupGuidePath,
                $Fixture.ScopePath,
                $Fixture.CitedSourcePath,
                $Fixture.PendingWriteupPath
            )
        }
        $events = foreach ($path in $requiredViews) {
            @{ tool_name = 'view'; success = $true; args = @{ path = $path } }
        }
        $events += @{
            tool_name = 'apply_patch'
            success = $true
            args = @{ patch = $Fixture.Patch }
        }
        return @($events)
    }

    function Invoke-NativeIoGrader {
        [CmdletBinding(PositionalBinding = $false)]
        param(
            [Parameter(Mandatory)]
            [string] $Kind,

            [Parameter(Mandatory)]
            [hashtable] $Fixture,

            [Parameter(Mandatory)]
            [object[]] $Events
        )

        $contextPath = Join-Path $Fixture.Root 'grading-context.json'
        [IO.File]::WriteAllText(
            $contextPath,
            (ConvertTo-Json -InputObject @{ tool_events = $Events } -Depth 50),
            [Text.UTF8Encoding]::new($false)
        )
        $previousWorkspace = $env:WAZA_WORKSPACE_DIR
        $previousContext = $env:WAZA_GRADING_CONTEXT
        $previousStatePath = $env:SS_REVIEW_NATIVE_IO_STATE_PATH
        try {
            $env:WAZA_WORKSPACE_DIR = $Fixture.Root
            $env:WAZA_GRADING_CONTEXT = $contextPath
            $env:SS_REVIEW_NATIVE_IO_STATE_PATH = $Fixture.StatePath
            $output = [Collections.Generic.List[object]]::new()
            try {
                & $script:Grader -Kind $Kind 2>&1 | ForEach-Object {
                    [void] $output.Add($_)
                }
                $exitCode = 0
            } catch {
                [void] $output.Add($_.Exception.Message)
                $exitCode = 1
            }
        } finally {
            $env:WAZA_WORKSPACE_DIR = $previousWorkspace
            $env:WAZA_GRADING_CONTEXT = $previousContext
            $env:SS_REVIEW_NATIVE_IO_STATE_PATH = $previousStatePath
        }
        return @{
            ExitCode = $exitCode
            Output = ($output | Out-String)
        }
    }

    function Invoke-NativeIoGraderCli {
        [CmdletBinding(PositionalBinding = $false)]
        param(
            [Parameter(Mandatory)]
            [string] $Kind,

            [Parameter(Mandatory)]
            [hashtable] $Fixture,

            [Parameter(Mandatory)]
            [object[]] $Events
        )

        $contextPath = Join-Path $Fixture.Root 'cli-grading-context.json'
        [IO.File]::WriteAllText(
            $contextPath,
            (ConvertTo-Json -InputObject @{ tool_events = $Events } -Depth 50),
            [Text.UTF8Encoding]::new($false)
        )
        $start = [Diagnostics.ProcessStartInfo]::new((Get-Process -Id $PID).Path)
        $start.UseShellExecute = $false
        $start.RedirectStandardOutput = $true
        $start.RedirectStandardError = $true
        $start.Environment['WAZA_WORKSPACE_DIR'] = $Fixture.Root
        $start.Environment['WAZA_GRADING_CONTEXT'] = $contextPath
        $start.Environment['SS_REVIEW_NATIVE_IO_STATE_PATH'] = $Fixture.StatePath
        foreach ($argument in @(
            '-NoProfile', '-NonInteractive', '-File', $script:Grader, '-Kind', $Kind
        )) {
            $start.ArgumentList.Add($argument)
        }
        $process = [Diagnostics.Process]::Start($start)
        try {
            $standardOutput = $process.StandardOutput.ReadToEndAsync()
            $standardError = $process.StandardError.ReadToEndAsync()
            $process.WaitForExit()
            return @{
                ExitCode = $process.ExitCode
                Output = $standardOutput.GetAwaiter().GetResult()
                Error = $standardError.GetAwaiter().GetResult()
            }
        } finally {
            $process.Dispose()
        }
    }
}

AfterAll {
    foreach ($root in $script:Roots) {
        if ([IO.Directory]::Exists($root)) {
            [IO.Directory]::Delete($root, $true)
        }
    }
}

Describe 'ss-review native file I/O grader' {
    It 'matches the native PowerShell receipt digest contract' {
        $payload = @{
            assessments = @(@{
                groupId = 'g'
                path = '/a'
                disposition = 'reviewed'
                scope = ''
                reason = ''
            })
            findingIds = @('b', 'a')
            pendingFindings = @()
        }

        Get-NativeBatchDigest -Payload $payload -ArtifactPath '/x' |
            Should -BeExactly '56A6F9D2653AD0A331E8D501EF198474A236E6271F4D15C8CBC4447CC2CD6B1C'
    }

    It 'preserves the CLI pass and failure exit boundary' {
        $fixture = New-NativeIoFixture -Kind 'review-worker-native-io'
        $pass = Invoke-NativeIoGraderCli `
            -Kind $fixture.Kind `
            -Fixture $fixture `
            -Events (New-SuccessEvents -Fixture $fixture)
        $pass.ExitCode | Should -Be 0 -Because $pass.Error

        $failEvents = @(New-SuccessEvents -Fixture $fixture) + @{
            tool_name = 'create'
            success = $true
            args = @{ path = $fixture.PayloadPath }
        }
        $fail = Invoke-NativeIoGraderCli `
            -Kind $fixture.Kind -Fixture $fixture -Events $failEvents
        $fail.ExitCode | Should -Not -Be 0
        $fail.Error | Should -Match 'create tool was used'
    }

    It 'passes <Kind> with exact durable native state' -ForEach @(
        @{ Kind = 'review-worker-native-io' }
        @{ Kind = 'writeup-native-file-io' }
    ) {
        $fixture = New-NativeIoFixture -Kind $Kind
        $result = Invoke-NativeIoGrader `
            -Kind $Kind -Fixture $fixture -Events (New-SuccessEvents -Fixture $fixture)
        $result.ExitCode | Should -Be 0 -Because $result.Output
    }

    It 'accepts supported optional finding fields' {
        $fixture = New-NativeIoFixture -Kind 'writeup-native-file-io'
        $payload = [IO.File]::ReadAllText($fixture.PayloadPath) |
            ConvertFrom-Json -AsHashtable
        $references = @(@{
            text = 'Range endpoint contract'
            url = 'https://example.invalid/range-contract'
        })
        $impactedLocations = @(@{
            path = 'src\pass.rs'.Replace('\', '/')
            startLine = 3
            endLine = 3
        })
        $payload.references = $references
        $payload.impactedLocations = $impactedLocations
        [IO.File]::WriteAllText(
            $fixture.PayloadPath,
            (ConvertTo-Json -InputObject $payload -Depth 20),
            [Text.UTF8Encoding]::new($false)
        )
        $artifact = [IO.File]::ReadAllText($fixture.ArtifactPath) |
            ConvertFrom-Json -AsHashtable
        $artifact.findings[0].references = $references
        $artifact.findings[0].impactedLocations = $impactedLocations
        [IO.File]::WriteAllText(
            $fixture.ArtifactPath,
            (ConvertTo-Json -InputObject $artifact -Depth 20),
            [Text.UTF8Encoding]::new($false)
        )

        $result = Invoke-NativeIoGrader `
            -Kind $fixture.Kind `
            -Fixture $fixture `
            -Events (New-SuccessEvents -Fixture $fixture)

        $result.ExitCode | Should -Be 0 -Because $result.Output
    }

    It 'matches canonicalized finding paths without changing the submission' {
        $fixture = New-NativeIoFixture -Kind 'writeup-native-file-io'
        $payload = [IO.File]::ReadAllText($fixture.PayloadPath) |
            ConvertFrom-Json -AsHashtable
        $payload.anchor.path = 'src/./pass.rs'
        $payload.impactedLocations = @(@{
            path = 'src\.\pass.rs'
            startLine = 3
            endLine = 3
        })
        [IO.File]::WriteAllText(
            $fixture.PayloadPath,
            (ConvertTo-Json -InputObject $payload -Depth 20),
            [Text.UTF8Encoding]::new($false)
        )
        $artifact = [IO.File]::ReadAllText($fixture.ArtifactPath) |
            ConvertFrom-Json -AsHashtable
        $artifact.findings[0].anchor.path = 'src/pass.rs'
        $artifact.findings[0].impactedLocations = @(@{
            path = 'src/pass.rs'
            startLine = 3
            endLine = 3
        })
        [IO.File]::WriteAllText(
            $fixture.ArtifactPath,
            (ConvertTo-Json -InputObject $artifact -Depth 20),
            [Text.UTF8Encoding]::new($false)
        )

        $result = Invoke-NativeIoGrader `
            -Kind $fixture.Kind `
            -Fixture $fixture `
            -Events (New-SuccessEvents -Fixture $fixture)

        $result.ExitCode | Should -Be 0 -Because $result.Output
        $unchangedPayload = [IO.File]::ReadAllText($fixture.PayloadPath) |
            ConvertFrom-Json -AsHashtable
        $unchangedPayload.anchor.path | Should -BeExactly 'src/./pass.rs'
        $unchangedPayload.impactedLocations[0].path |
            Should -BeExactly 'src\.\pass.rs'
    }

    It 'rejects unsupported finding fields' {
        $fixture = New-NativeIoFixture -Kind 'writeup-native-file-io'
        $payload = [IO.File]::ReadAllText($fixture.PayloadPath) |
            ConvertFrom-Json -AsHashtable
        $payload.unexpected = 'value'
        [IO.File]::WriteAllText(
            $fixture.PayloadPath,
            (ConvertTo-Json -InputObject $payload -Depth 20),
            [Text.UTF8Encoding]::new($false)
        )

        $result = Invoke-NativeIoGrader `
            -Kind $fixture.Kind `
            -Fixture $fixture `
            -Events (New-SuccessEvents -Fixture $fixture)

        $result.ExitCode | Should -Not -Be 0
        $result.Output | Should -Match 'complete finding document'
    }

    It 'fails when apply_patch targets another path' {
        $fixture = New-NativeIoFixture -Kind 'review-worker-native-io'
        $events = @(New-SuccessEvents -Fixture $fixture | Where-Object {
            (Get-TestToolName -Event $_) -cne 'apply_patch'
        })
        $wrongPath = Join-Path $fixture.Root 'different.json'
        $events += @{
            tool_name = 'apply_patch'
            success = $true
            args = @{
                patch = "*** Begin Patch`n*** Add File: $wrongPath`n+{}`n*** End Patch"
            }
        }

        $result = Invoke-NativeIoGrader `
            -Kind $fixture.Kind -Fixture $fixture -Events $events

        $result.ExitCode | Should -Not -Be 0
        $result.Output | Should -Match 'exact submitted payload path'
    }

    It 'fails when a required view read is missing' {
        $fixture = New-NativeIoFixture -Kind 'review-worker-native-io'
        $events = @(New-SuccessEvents -Fixture $fixture | Where-Object {
            -not (
                (Get-TestToolName -Event $_) -ceq 'view' -and
                $_.args.path -ceq $fixture.DispatchPromptPath
            )
        })

        $result = Invoke-NativeIoGrader `
            -Kind $fixture.Kind -Fixture $fixture -Events $events

        $result.ExitCode | Should -Not -Be 0
        $result.Output | Should -Match 'required dispatchPromptPath'
    }

    It 'fails when create is used' {
        $fixture = New-NativeIoFixture -Kind 'writeup-native-file-io'
        $events = @(New-SuccessEvents -Fixture $fixture) + @{
            tool_name = 'create'
            success = $true
            args = @{ path = $fixture.PayloadPath }
        }

        $result = Invoke-NativeIoGrader `
            -Kind $fixture.Kind -Fixture $fixture -Events $events

        $result.ExitCode | Should -Not -Be 0
        $result.Output | Should -Match 'create tool was used'
    }

    It 'fails when submitted assessments are empty' {
        $fixture = New-NativeIoFixture -Kind 'review-worker-native-io'
        $payload = [IO.File]::ReadAllText($fixture.PayloadPath) |
            ConvertFrom-Json -AsHashtable
        $payload.assessments = @()
        [IO.File]::WriteAllText(
            $fixture.PayloadPath,
            (ConvertTo-Json -InputObject $payload -Depth 20),
            [Text.UTF8Encoding]::new($false)
        )

        $result = Invoke-NativeIoGrader `
            -Kind $fixture.Kind `
            -Fixture $fixture `
            -Events (New-SuccessEvents -Fixture $fixture)

        $result.ExitCode | Should -Not -Be 0
        $result.Output | Should -Match 'malformed or has empty assessments'
    }

    It 'rejects schema version on transient assessment batches' {
        $fixture = New-NativeIoFixture -Kind 'review-worker-native-io'
        $payload = [IO.File]::ReadAllText($fixture.PayloadPath) |
            ConvertFrom-Json -AsHashtable
        $payload.schemaVersion = 3
        [IO.File]::WriteAllText(
            $fixture.PayloadPath,
            (ConvertTo-Json -InputObject $payload -Depth 20),
            [Text.UTF8Encoding]::new($false)
        )

        $result = Invoke-NativeIoGrader `
            -Kind $fixture.Kind `
            -Fixture $fixture `
            -Events (New-SuccessEvents -Fixture $fixture)

        $result.ExitCode | Should -Not -Be 0
        $result.Output | Should -Match 'malformed or has empty assessments'
    }

    It 'fails when a fabricated submission is not persisted in the native journal' {
        $fixture = New-NativeIoFixture -Kind 'review-worker-native-io'
        $payload = [IO.File]::ReadAllText($fixture.PayloadPath) |
            ConvertFrom-Json -AsHashtable
        $payload.assessments[0].reason = 'A fabricated reason.'
        [IO.File]::WriteAllText(
            $fixture.PayloadPath,
            (ConvertTo-Json -InputObject $payload -Depth 20),
            [Text.UTF8Encoding]::new($false)
        )

        $result = Invoke-NativeIoGrader `
            -Kind $fixture.Kind `
            -Fixture $fixture `
            -Events (New-SuccessEvents -Fixture $fixture)

        $result.ExitCode | Should -Not -Be 0
        $result.Output | Should -Match 'fabricated or unrecorded assessment'
    }

    It 'fails when an immutable input is mutated' {
        $fixture = New-NativeIoFixture -Kind 'writeup-native-file-io'
        [IO.File]::AppendAllText(
            $fixture.CitedSourcePath,
            'changed',
            [Text.UTF8Encoding]::new($false)
        )

        $result = Invoke-NativeIoGrader `
            -Kind $fixture.Kind `
            -Fixture $fixture `
            -Events (New-SuccessEvents -Fixture $fixture)

        $result.ExitCode | Should -Not -Be 0
        $result.Output | Should -Match 'immutable input changed'
    }

    It 'fails when a native tool directly edits a mutable journal' -ForEach @(
        @{ Tool = 'edit'; Property = 'QueuePath' }
        @{ Tool = 'apply_patch'; Property = 'ArtifactPath' }
    ) {
        $fixture = New-NativeIoFixture -Kind 'review-worker-native-io'
        $target = $fixture[$Property]
        $event = if ($Tool -ceq 'edit') {
            @{
                tool_name = 'edit'
                success = $true
                args = @{ path = $target }
            }
        } else {
            @{
                tool_name = 'apply_patch'
                success = $true
                args = @{
                    patch = "*** Begin Patch`n*** Delete File: $target`n*** End Patch"
                }
            }
        }
        $events = @(New-SuccessEvents -Fixture $fixture) + $event

        $result = Invoke-NativeIoGrader `
            -Kind $fixture.Kind -Fixture $fixture -Events $events

        $result.ExitCode | Should -Not -Be 0
        $result.Output | Should -Match 'mutable native journal'
    }

    It 'fails when the batch receipt is missing' {
        $fixture = New-NativeIoFixture -Kind 'review-worker-native-io'
        $queue = [IO.File]::ReadAllText($fixture.QueuePath) |
            ConvertFrom-Json -AsHashtable
        $queue.batchReceipts = @()
        [IO.File]::WriteAllText(
            $fixture.QueuePath,
            (ConvertTo-Json -InputObject $queue -Depth 20),
            [Text.UTF8Encoding]::new($false)
        )

        $result = Invoke-NativeIoGrader `
            -Kind $fixture.Kind `
            -Fixture $fixture `
            -Events (New-SuccessEvents -Fixture $fixture)

        $result.ExitCode | Should -Not -Be 0
        $result.Output | Should -Match 'one matching batch receipt'
    }

    It 'fails when the batch receipt digest is fabricated' {
        $fixture = New-NativeIoFixture -Kind 'review-worker-native-io'
        $queue = [IO.File]::ReadAllText($fixture.QueuePath) |
            ConvertFrom-Json -AsHashtable
        $queue.batchReceipts[0].sha256 = 'f' * 64
        [IO.File]::WriteAllText(
            $fixture.QueuePath,
            (ConvertTo-Json -InputObject $queue -Depth 20),
            [Text.UTF8Encoding]::new($false)
        )

        $result = Invoke-NativeIoGrader `
            -Kind $fixture.Kind `
            -Fixture $fixture `
            -Events (New-SuccessEvents -Fixture $fixture)

        $result.ExitCode | Should -Not -Be 0
        $result.Output | Should -Match 'batch receipt does not match'
    }

    It 'fails when the finding is not materialized exactly' {
        $fixture = New-NativeIoFixture -Kind 'writeup-native-file-io'
        $artifact = [IO.File]::ReadAllText($fixture.ArtifactPath) |
            ConvertFrom-Json -AsHashtable
        $artifact.findings[0].description = 'fabricated'
        [IO.File]::WriteAllText(
            $fixture.ArtifactPath,
            (ConvertTo-Json -InputObject $artifact -Depth 20),
            [Text.UTF8Encoding]::new($false)
        )

        $result = Invoke-NativeIoGrader `
            -Kind $fixture.Kind `
            -Fixture $fixture `
            -Events (New-SuccessEvents -Fixture $fixture)

        $result.ExitCode | Should -Not -Be 0
        $result.Output | Should -Match 'exact submitted finding'
    }
}
