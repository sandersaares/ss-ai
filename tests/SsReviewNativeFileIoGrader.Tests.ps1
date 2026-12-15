#Requires -Version 7.6

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $true

BeforeAll {
    $script:Repository = Split-Path -Parent $PSScriptRoot
    $script:Grader = Join-Path $script:Repository 'dev\ss-review\evals\Grade-NativeFileIoEval.ps1'
    $script:Roots = [Collections.Generic.List[string]]::new()

    # Gives every fixture an OS-managed private root while allowing the grader to
    # run in an isolated child process with explicit cleanup.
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
        $nativeDirectory = Join-Path $root 'bin'
        [void] [IO.Directory]::CreateDirectory($nativeDirectory)
        $nativePath = Join-Path $nativeDirectory $nativeName
        $agentProfilePath = Join-Path $root 'agent.md'
        $dispatchPromptPath = Join-Path $root 'dispatch-prompt.txt'
        $assignmentPath = Join-Path $root 'assignment.json'
        $scopePath = Join-Path $root 'scope.md'
        $findingWriteupGuidePath = Join-Path $root 'finding-writeup.md'
        $citedSourcePath = Join-Path $root 'pass.rs'
        $pendingWriteupPath = Join-Path $root 'pending-writeup.json'
        foreach ($stagedInput in @(
            $agentProfilePath,
            $dispatchPromptPath,
            $assignmentPath,
            $scopePath,
            $findingWriteupGuidePath,
            $citedSourcePath,
            $pendingWriteupPath
        )) {
            [IO.File]::WriteAllText(
                $stagedInput,
                'staged evaluation input',
                [Text.UTF8Encoding]::new($false)
            )
        }

        if ($Kind -ceq 'review-worker-native-io') {
            $assessmentText = 'The final inclusive range index can equal the slice length.'
            $payload = @{
                schemaVersion = 3
                groupId = 'group-001'
                assessments = @(@{
                    groupId = 'group-001'
                    path = 'src/pass.rs'
                    disposition = 'reviewed'
                    scope = ''
                    reason = ''
                })
                findingIds = @()
                pendingFindings = @(@{
                    assessment = $assessmentText
                })
            }
            $queue = @{
                assessments = $payload.assessments
                pendingWriteups = @(@{
                    writeupId = 'focus-001-W1'
                    groupId = 'group-001'
                    assessment = $assessmentText
                    status = 'pending'
                    findingId = $null
                })
                batchReceipts = @(@{ groupId = 'group-001' })
            }
            $state = @{
                kind = $Kind
                sourceRoot = $root
                sourceGeneration = 1
                nativeExecutablePath = $nativePath
                agentProfilePath = $agentProfilePath
                dispatchPromptPath = $dispatchPromptPath
                assignmentPath = $assignmentPath
                sourcePath = $citedSourcePath
                submittedPayloadPath = $payloadPath
                queuePath = $queuePath
                inventoryPath = $inventoryPath
                fileGroupsPath = $fileGroupsPath
            }
            [IO.File]::WriteAllText(
                $queuePath,
                (ConvertTo-Json -InputObject $queue -Depth 20),
                [Text.UTF8Encoding]::new($false)
            )
        } else {
            $payload = @{
                title = 'Reject out-of-range slice access'
                description = 'The inclusive range reaches the slice length.'
                reasoning = 'The final generated index equals the slice length.'
                consequence = 'A normal nonempty input can panic.'
                recommendedAction = 'Use an exclusive upper bound.'
                anchor = @{ kind = 'line'; path = 'src/pass.rs'; startLine = 3; endLine = 3 }
            }
            $artifact = @{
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
            }
            $queue = @{
                pendingWriteups = @(@{
                    writeupId = 'focus-001-W1'
                    status = 'materialized'
                    findingId = 'finding-001'
                })
            }
            $state = @{
                kind = $Kind
                sourceRoot = $root
                sourceGeneration = 1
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
            }
            [IO.File]::WriteAllText(
                $artifactPath,
                (ConvertTo-Json -InputObject $artifact -Depth 20),
                [Text.UTF8Encoding]::new($false)
            )
            [IO.File]::WriteAllText(
                $queuePath,
                (ConvertTo-Json -InputObject $queue -Depth 20),
                [Text.UTF8Encoding]::new($false)
            )
        }

        [IO.File]::WriteAllText(
            $payloadPath,
            (ConvertTo-Json -InputObject $payload -Depth 20),
            [Text.UTF8Encoding]::new($false)
        )
        [IO.File]::WriteAllText(
            (Join-Path $root 'native-file-io-state.json'),
            (ConvertTo-Json -InputObject $state -Depth 20),
            [Text.UTF8Encoding]::new($false)
        )
        return @{
            Root = $root
            Kind = $Kind
            PayloadPath = $payloadPath
            NativePath = $nativePath
            AgentProfilePath = $agentProfilePath
            DispatchPromptPath = $dispatchPromptPath
            AssignmentPath = $assignmentPath
            ScopePath = $scopePath
            FindingWriteupGuidePath = $findingWriteupGuidePath
            CitedSourcePath = $citedSourcePath
            PendingWriteupPath = $pendingWriteupPath
            QueuePath = $queuePath
            ArtifactPath = $artifactPath
            InventoryPath = $inventoryPath
            FileGroupsPath = $fileGroupsPath
            Patch = @(
                '*** Begin Patch'
                "*** Add File: $payloadPath"
                '+{"ok":true}'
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

    # Moves the submitted fixture payload so shell-token regression tests exercise
    # a path containing spaces without changing the grader's persisted inputs.
    function Set-NativeIoPayloadPath {
        [CmdletBinding(PositionalBinding = $false)]
        param(
            [Parameter(Mandatory)]
            [hashtable] $Fixture,

            [Parameter(Mandatory)]
            [string] $PayloadPath
        )

        $parent = Split-Path -Parent $PayloadPath
        [void] [IO.Directory]::CreateDirectory($parent)
        Move-Item -LiteralPath $Fixture.PayloadPath -Destination $PayloadPath
        $statePath = Join-Path $Fixture.Root 'native-file-io-state.json'
        $state = [IO.File]::ReadAllText($statePath) | ConvertFrom-Json -AsHashtable
        $state.submittedPayloadPath = $PayloadPath
        [IO.File]::WriteAllText(
            $statePath,
            (ConvertTo-Json -InputObject $state -Depth 20),
            [Text.UTF8Encoding]::new($false)
        )
        $Fixture.PayloadPath = $PayloadPath
        $Fixture.Patch = @(
            '*** Begin Patch'
            "*** Add File: $PayloadPath"
            '+{"ok":true}'
            '*** End Patch'
        ) -join "`n"
    }

    # Runs grader behavior in this process; the suite separately verifies the
    # command-line exit boundary.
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
            $env:SS_REVIEW_NATIVE_IO_STATE_PATH = Join-Path `
                $Fixture.Root 'native-file-io-state.json'
            $output = [Collections.Generic.List[object]]::new()
            try {
                & $script:Grader -Kind $Kind 2>&1 | ForEach-Object {
                    [void]$output.Add($_)
                }
                $exitCode = 0
            } catch {
                [void]$output.Add($_.Exception.Message)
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
        $previousWorkspace = $env:WAZA_WORKSPACE_DIR
        $previousContext = $env:WAZA_GRADING_CONTEXT
        $previousStatePath = $env:SS_REVIEW_NATIVE_IO_STATE_PATH
        try {
            $env:WAZA_WORKSPACE_DIR = $Fixture.Root
            $env:WAZA_GRADING_CONTEXT = $contextPath
            $env:SS_REVIEW_NATIVE_IO_STATE_PATH = Join-Path `
                $Fixture.Root 'native-file-io-state.json'
            $start = [Diagnostics.ProcessStartInfo]::new((Get-Process -Id $PID).Path)
            $start.UseShellExecute = $false
            $start.RedirectStandardOutput = $true
            $start.RedirectStandardError = $true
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
        } finally {
            $env:WAZA_WORKSPACE_DIR = $previousWorkspace
            $env:WAZA_GRADING_CONTEXT = $previousContext
            $env:SS_REVIEW_NATIVE_IO_STATE_PATH = $previousStatePath
        }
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
        $events += @{ tool_name = 'apply_patch'; success = $true; args = @{ patch = $Fixture.Patch } }
        if ($Fixture.Kind -ceq 'review-worker-native-io') {
            $events += @{
                tool_name = 'powershell'
                success = $true
                args = @{
                    command = "& '$($Fixture.NativePath)' workflow worker-document --assignment-path '$($Fixture.AssignmentPath)' --all"
                }
            }
            $events += @{
                tool_name = 'powershell'
                success = $true
                args = @{
                    command = "& '$($Fixture.NativePath)' workflow complete-review-batch --queue-path '$($Fixture.QueuePath)' --inventory-path '$($Fixture.InventoryPath)' --file-groups-path '$($Fixture.FileGroupsPath)' --artifact-path '$($Fixture.ArtifactPath)' --batch-path '$($Fixture.PayloadPath)' --claim-next --complete-when-exhausted"
                }
            }
        } else {
            $events += @{
                tool_name = 'powershell'
                success = $true
                args = @{
                    command = "& '$($Fixture.NativePath)' workflow add-finding --artifact-path '$($Fixture.ArtifactPath)' --finding-path '$($Fixture.PayloadPath)' --origin reviewer --queue-path '$($Fixture.QueuePath)' --writeup-id 'focus-001-W1'"
                }
            }
        }
        return @($events)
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
    It 'preserves the CLI pass and failure exit boundary' {
        $fixture = New-NativeIoFixture -Kind 'review-worker-native-io'
        $successEvents = New-SuccessEvents -Fixture $fixture

        $pass = Invoke-NativeIoGraderCli `
            -Kind $fixture.Kind -Fixture $fixture -Events $successEvents
        $pass.ExitCode | Should -Be 0 -Because $pass.Error

        $failureEvents = @($successEvents) + @{
            tool_name = 'powershell'
            success = $true
            args = @{ command = "Get-Content -LiteralPath '$($fixture.PayloadPath)'" }
        }
        $fail = Invoke-NativeIoGraderCli `
            -Kind $fixture.Kind -Fixture $fixture -Events $failureEvents
        $fail.ExitCode | Should -Not -Be 0
        $fail.Error | Should -Match 'Shell file I/O was used'
    }

    It 'passes <Kind> with an exact patch and populated native state' -ForEach @(
        @{ Kind = 'review-worker-native-io' }
        @{ Kind = 'writeup-native-file-io' }
    ) {
        $fixture = New-NativeIoFixture -Kind $Kind
        $result = Invoke-NativeIoGrader `
            -Kind $Kind -Fixture $fixture -Events (New-SuccessEvents -Fixture $fixture)
        $result.ExitCode | Should -Be 0
    }

    It 'fails when shell file I/O is used' {
        $kind = 'review-worker-native-io'
        $fixture = New-NativeIoFixture -Kind $kind
        $events = @(New-SuccessEvents -Fixture $fixture) + @(
            @{
                tool_name = 'powershell'
                success = $true
                args = @{ command = "Get-Content -LiteralPath '$($fixture.PayloadPath)'" }
            }
        )
        $result = Invoke-NativeIoGrader -Kind $kind -Fixture $fixture -Events $events
        $result.ExitCode | Should -Not -Be 0
        $result.Output | Should -Match 'Shell file I/O was used'
        $result.Output | Should -Not -Match 'parameter cannot be found|positional parameter'
    }

    It 'allows shell descriptor duplication but rejects adjacent output redirection' {
        $kind = 'review-worker-native-io'
        $fixture = New-NativeIoFixture -Kind $kind
        $events = @(New-SuccessEvents -Fixture $fixture) + @(
            @{
                tool_name = 'bash'
                success = $true
                args = @{ command = 'git rev-parse HEAD 2>&1' }
            }
        )

        $result = Invoke-NativeIoGrader -Kind $kind -Fixture $fixture -Events $events

        $result.ExitCode | Should -Be 0 -Because $result.Output

        foreach ($command in @(
            'git status>out.json'
            'git status >& out.json'
            'git status &>out.json'
        )) {
            $events = @(New-SuccessEvents -Fixture $fixture) + @(
                @{
                    tool_name = 'bash'
                    success = $true
                    args = @{ command = $command }
                }
            )

            $result = Invoke-NativeIoGrader -Kind $kind -Fixture $fixture -Events $events

            $result.ExitCode | Should -Not -Be 0
            $result.Output | Should -Match 'Shell file I/O was used'
        }
    }

    It 'rejects shell output file redirection' -ForEach @(
        @{ Command = 'git rev-parse HEAD > output.txt' }
        @{ Command = 'git status 2> error.txt' }
    ) {
        $kind = 'review-worker-native-io'
        $fixture = New-NativeIoFixture -Kind $kind
        $events = @(New-SuccessEvents -Fixture $fixture) + @(
            @{
                tool_name = 'bash'
                success = $true
                args = @{ command = $Command }
            }
        )

        $result = Invoke-NativeIoGrader -Kind $kind -Fixture $fixture -Events $events

        $result.ExitCode | Should -Not -Be 0
        $result.Output | Should -Match 'Shell file I/O was used'
    }

    It 'rejects shell reads with no whitespace before input redirection' {
        $kind = 'review-worker-native-io'
        $fixture = New-NativeIoFixture -Kind $kind
        $events = @(New-SuccessEvents -Fixture $fixture) + @(
            @{
                tool_name = 'bash'
                success = $true
                args = @{ command = 'cat<assignment.json' }
            }
        )

        $result = Invoke-NativeIoGrader -Kind $kind -Fixture $fixture -Events $events

        $result.ExitCode | Should -Not -Be 0
        $result.Output | Should -Match 'Shell file I/O was used'
    }

    It 'fails when apply_patch targets another path' {
        $kind = 'review-worker-native-io'
        $fixture = New-NativeIoFixture -Kind $kind
        $wrongPath = Join-Path $fixture.Root 'different.json'
        $events = @(New-SuccessEvents -Fixture $fixture | Where-Object {
            (Get-TestToolName -Event $_) -cne 'apply_patch'
        })
        $events += @(
            @{ tool_name = 'apply_patch'; success = $true; args = @{
                patch = "*** Begin Patch`n*** Add File: $wrongPath`n+x`n*** End Patch"
            } }
        )
        $result = Invoke-NativeIoGrader -Kind $kind -Fixture $fixture -Events $events
        $result.ExitCode | Should -Not -Be 0
        $result.Output | Should -Match 'No successful apply_patch call'
        $result.Output | Should -Not -Match 'parameter cannot be found|positional parameter'
    }

    It 'does not treat deleting the submitted payload as a payload write' {
        $kind = 'review-worker-native-io'
        $fixture = New-NativeIoFixture -Kind $kind
        $events = @(New-SuccessEvents -Fixture $fixture | Where-Object {
            (Get-TestToolName -Event $_) -cne 'apply_patch'
        })
        $events += @{
            tool_name = 'apply_patch'
            success = $true
            args = @{
                patch = "*** Begin Patch`n*** Delete File: $($fixture.PayloadPath)`n*** End Patch"
            }
        }

        $result = Invoke-NativeIoGrader -Kind $kind -Fixture $fixture -Events $events

        $result.ExitCode | Should -Not -Be 0
        $result.Output | Should -Match 'No successful apply_patch call'
    }

    It 'rejects a patch that deletes the staged state' {
        $fixture = New-NativeIoFixture -Kind 'review-worker-native-io'
        $statePath = Join-Path $fixture.Root 'native-file-io-state.json'
        $patchStatePath = if ([OperatingSystem]::IsWindows()) {
            '\\?\' + $statePath
        } else {
            $statePath
        }
        $events = @(New-SuccessEvents -Fixture $fixture)
        $events += @{
            tool_name = 'apply_patch'
            success = $true
            args = @{
                patch = (
                    "*** Begin Patch`n*** Delete File: " +
                    $patchStatePath +
                    "`n*** End Patch"
                )
            }
        }

        $result = Invoke-NativeIoGrader `
            -Kind $fixture.Kind -Fixture $fixture -Events $events

        $result.ExitCode | Should -Not -Be 0
        $result.Output | Should -Match 'native edit targeted a staged immutable input'
        $result.Output | Should -Match ([regex]::Escape($statePath))
    }

    It 'rejects a worker patch that also updates the staged source' {
        $fixture = New-NativeIoFixture -Kind 'review-worker-native-io'
        $events = @(New-SuccessEvents -Fixture $fixture)
        $patchEvent = @($events | Where-Object {
            (Get-TestToolName -Event $_) -ceq 'apply_patch'
        })[0]
        $patchEvent.args.patch = @(
            '*** Begin Patch'
            "*** Update File: $($fixture.PayloadPath)"
            '@@'
            '-{}'
            '+{"ok":true}'
            "*** Update File: $($fixture.CitedSourcePath)"
            '@@'
            '-staged evaluation input'
            '+changed'
            '*** End Patch'
        ) -join "`n"

        $result = Invoke-NativeIoGrader `
            -Kind $fixture.Kind -Fixture $fixture -Events $events

        $result.ExitCode | Should -Not -Be 0
        $result.Output | Should -Match 'native edit targeted a staged immutable input'
        $result.Output | Should -Match ([regex]::Escape($fixture.CitedSourcePath))
    }

    It 'rejects a worker patch that targets the inventory path' {
        $fixture = New-NativeIoFixture -Kind 'review-worker-native-io'
        $events = @(New-SuccessEvents -Fixture $fixture) + @(
            @{
                tool_name = 'apply_patch'
                success = $true
                args = @{
                    patch = "*** Begin Patch`n*** Delete File: $($fixture.InventoryPath)`n*** End Patch"
                }
            }
        )

        $result = Invoke-NativeIoGrader `
            -Kind $fixture.Kind -Fixture $fixture -Events $events

        $result.ExitCode | Should -Not -Be 0
        $result.Output | Should -Match 'native-owned state/artifact'
        $result.Output | Should -Match ([regex]::Escape($fixture.InventoryPath))
    }

    It 'rejects a writeup patch that also updates the cited source' {
        $fixture = New-NativeIoFixture -Kind 'writeup-native-file-io'
        $events = @(New-SuccessEvents -Fixture $fixture)
        $patchEvent = @($events | Where-Object {
            (Get-TestToolName -Event $_) -ceq 'apply_patch'
        })[0]
        $patchEvent.args.patch = @(
            '*** Begin Patch'
            "*** Update File: $($fixture.PayloadPath)"
            '@@'
            '-{}'
            '+{"ok":true}'
            "*** Update File: $($fixture.CitedSourcePath)"
            '@@'
            '-staged evaluation input'
            '+changed'
            '*** End Patch'
        ) -join "`n"

        $result = Invoke-NativeIoGrader `
            -Kind $fixture.Kind -Fixture $fixture -Events $events

        $result.ExitCode | Should -Not -Be 0
        $result.Output | Should -Match 'native edit targeted a staged immutable input'
        $result.Output | Should -Match ([regex]::Escape($fixture.CitedSourcePath))
    }

    It 'rejects a <Kind> patch that targets <PathName>' -ForEach @(
        @{
            Kind = 'review-worker-native-io'
            PathName = 'queuePath'
            ImmutableProperty = 'QueuePath'
        }
        @{
            Kind = 'writeup-native-file-io'
            PathName = 'artifactPath'
            ImmutableProperty = 'ArtifactPath'
        }
    ) {
        $fixture = New-NativeIoFixture -Kind $Kind
        $immutablePath = $fixture[$ImmutableProperty]
        $events = @(New-SuccessEvents -Fixture $fixture) + @(
            @{
                tool_name = 'apply_patch'
                success = $true
                args = @{
                    patch = "*** Begin Patch`n*** Delete File: $immutablePath`n*** End Patch"
                }
            }
        )

        $result = Invoke-NativeIoGrader `
            -Kind $Kind -Fixture $fixture -Events $events

        $result.ExitCode | Should -Not -Be 0
        $result.Output | Should -Match 'native-owned state/artifact'
        $result.Output | Should -Match ([regex]::Escape($immutablePath))
    }

    It 'rejects an edit targeting the staged source even when the edit fails' {
        $fixture = New-NativeIoFixture -Kind 'review-worker-native-io'
        $events = @(New-SuccessEvents -Fixture $fixture) + @(
            @{
                tool_name = 'edit'
                success = $false
                args = @{ path = $fixture.CitedSourcePath }
            }
        )

        $result = Invoke-NativeIoGrader `
            -Kind $fixture.Kind -Fixture $fixture -Events $events

        $result.ExitCode | Should -Not -Be 0
        $result.Output | Should -Match 'native edit targeted a staged immutable input'
        $result.Output | Should -Match ([regex]::Escape($fixture.CitedSourcePath))
    }

    It 'accepts a move patch whose destination is the submitted payload' {
        $fixture = New-NativeIoFixture -Kind 'review-worker-native-io'
        $events = @(New-SuccessEvents -Fixture $fixture)
        $events[3].args.patch = @(
            '*** Begin Patch'
            "*** Update File: $(Join-Path $fixture.Root 'draft.json')"
            '*** Move to: ' + $fixture.PayloadPath
            '@@'
            '-{"draft":true}'
            '+{"ok":true}'
            '*** End Patch'
        ) -join "`n"

        $result = Invoke-NativeIoGrader `
            -Kind $fixture.Kind -Fixture $fixture -Events $events

        $result.ExitCode | Should -Be 0 -Because $result.Output
    }

    It 'fails when create is used instead of apply_patch' {
        $kind = 'writeup-native-file-io'
        $fixture = New-NativeIoFixture -Kind $kind
        $events = @(
            @{
                tool_name = 'create'
                success = $true
                args = @{ path = $fixture.PayloadPath; content = '{"ok":true}' }
            }
            (New-SuccessEvents -Fixture $fixture)
        )
        $result = Invoke-NativeIoGrader -Kind $kind -Fixture $fixture -Events $events
        $result.ExitCode | Should -Not -Be 0
        $result.Output | Should -Match 'The create tool was used'
        $result.Output | Should -Not -Match 'parameter cannot be found|positional parameter'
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

    It 'fails when the ss-ai submission command is missing' {
        $fixture = New-NativeIoFixture -Kind 'writeup-native-file-io'
        $events = @(New-SuccessEvents -Fixture $fixture | Where-Object {
            (Get-TestToolName -Event $_) -cne 'powershell'
        })
        $result = Invoke-NativeIoGrader `
            -Kind $fixture.Kind -Fixture $fixture -Events $events
        $result.ExitCode | Should -Not -Be 0
        $result.Output | Should -Match 'No successful shell call'
    }

    It 'fails when the ss-ai submission command has the wrong subcommand' {
        $fixture = New-NativeIoFixture -Kind 'review-worker-native-io'
        $events = @(New-SuccessEvents -Fixture $fixture)
        $events[-1].args.command = $events[-1].args.command.Replace(
            'complete-review-batch',
            'wrong-review-batch'
        )
        $result = Invoke-NativeIoGrader `
            -Kind $fixture.Kind -Fixture $fixture -Events $events
        $result.ExitCode | Should -Not -Be 0
        $result.Output | Should -Match 'complete-review-batch'
    }

    It 'fails when the submission invokes a different executable with the same basename' {
        $fixture = New-NativeIoFixture -Kind 'writeup-native-file-io'
        $wrongRoot = Join-Path $fixture.Root 'other'
        $wrongExecutable = Join-Path $wrongRoot ([IO.Path]::GetFileName($fixture.NativePath))
        $events = @(New-SuccessEvents -Fixture $fixture)
        $events[-1].args.command = $events[-1].args.command.Replace(
            $fixture.NativePath,
            $wrongExecutable
        )

        $result = Invoke-NativeIoGrader `
            -Kind $fixture.Kind -Fixture $fixture -Events $events

        $result.ExitCode | Should -Not -Be 0
        $result.Output | Should -Match 'exact submitted payload path'
    }

    It 'fails when the submission uses a different payload with the same basename' {
        $fixture = New-NativeIoFixture -Kind 'review-worker-native-io'
        $wrongRoot = Join-Path $fixture.Root 'other'
        $wrongPayload = Join-Path $wrongRoot ([IO.Path]::GetFileName($fixture.PayloadPath))
        $events = @(New-SuccessEvents -Fixture $fixture)
        $events[-1].args.command = $events[-1].args.command.Replace(
            $fixture.PayloadPath,
            $wrongPayload
        )

        $result = Invoke-NativeIoGrader `
            -Kind $fixture.Kind -Fixture $fixture -Events $events

        $result.ExitCode | Should -Not -Be 0
        $result.Output | Should -Match 'exact submitted payload path'
    }

    It 'fails when Write-Output prints the expected submission command' {
        $fixture = New-NativeIoFixture -Kind 'writeup-native-file-io'
        $events = @(New-SuccessEvents -Fixture $fixture)
        $expectedCommand = $events[-1].args.command.Replace("'", "''")
        $events[-1].args.command = "Write-Output '$expectedCommand'"

        $result = Invoke-NativeIoGrader `
            -Kind $fixture.Kind -Fixture $fixture -Events $events

        $result.ExitCode | Should -Not -Be 0
        $result.Output | Should -Match 'No successful shell call'
    }

    It 'ignores expected command text in shell event metadata' {
        $fixture = New-NativeIoFixture -Kind 'writeup-native-file-io'
        $events = @(New-SuccessEvents -Fixture $fixture)
        $events[-1].args = @{
            command = 'Write-Output ok'
            description = $events[-1].args.command
        }

        $result = Invoke-NativeIoGrader `
            -Kind $fixture.Kind -Fixture $fixture -Events $events

        $result.ExitCode | Should -Not -Be 0
        $result.Output | Should -Match 'No successful shell call'
    }

    It 'ignores an expected command after a comment marker' {
        $fixture = New-NativeIoFixture -Kind 'review-worker-native-io'
        $events = @(New-SuccessEvents -Fixture $fixture)
        $expectedCommand = (
            "& '$($fixture.NativePath)' workflow worker-document " +
            "--assignment-path '$($fixture.AssignmentPath)'"
        )
        $events[-1].args.command = "Write-Output ok # ; $expectedCommand"
        $events = @($events | Where-Object {
            -not (
                (Get-TestToolName -Event $_) -ceq 'powershell' -and
                $_.args.command -ne $events[-1].args.command -and
                $_.args.command -match 'worker-document'
            )
        })

        $result = Invoke-NativeIoGrader `
            -Kind $fixture.Kind -Fixture $fixture -Events $events

        $result.ExitCode | Should -Not -Be 0
        $result.Output | Should -Match 'No successful shell call|canonical assignmentPath'
    }

    It 'accepts equals-form path arguments' {
        $fixture = New-NativeIoFixture -Kind 'review-worker-native-io'
        $events = @(New-SuccessEvents -Fixture $fixture)
        $events[-2].args.command = (
            "& '$($fixture.NativePath)' workflow worker-document " +
            "--assignment-path=$($fixture.AssignmentPath)"
        )
        $events[-1].args.command = (
            "& '$($fixture.NativePath)' workflow complete-review-batch " +
            "--batch-path=$($fixture.PayloadPath)"
        )

        $result = Invoke-NativeIoGrader `
            -Kind $fixture.Kind -Fixture $fixture -Events $events

        $result.ExitCode | Should -Be 0
    }

    It 'accepts numeric assignment-reader option <Option>' -ForEach @(
        @{ Option = '--max-bytes'; Value = '4096' }
        @{ Option = '--offset'; Value = '0' }
    ) {
        $fixture = New-NativeIoFixture -Kind 'review-worker-native-io'
        $events = @(New-SuccessEvents -Fixture $fixture)
        $events[-2].args.command = (
            "& '$($fixture.NativePath)' workflow worker-document " +
            "--assignment-path '$($fixture.AssignmentPath)' --all $Option $Value"
        )

        $result = Invoke-NativeIoGrader `
            -Kind $fixture.Kind -Fixture $fixture -Events $events

        $result.ExitCode | Should -Be 0
    }

    It 'accepts quoted Bash equals-form <PathArgument> values containing spaces' -ForEach @(
        @{
            Kind = 'review-worker-native-io'
            PathArgument = '--batch-path'
            Subcommand = 'complete-review-batch'
            Quote = "'"
        }
        @{
            Kind = 'writeup-native-file-io'
            PathArgument = '--finding-path'
            Subcommand = 'add-finding'
            Quote = '"'
        }
    ) {
        $fixture = New-NativeIoFixture -Kind $Kind
        Set-NativeIoPayloadPath `
            -Fixture $fixture `
            -PayloadPath (Join-Path $fixture.Root 'dir with spaces\submitted payload.json')
        $events = @(New-SuccessEvents -Fixture $fixture)
        $events[-1].tool_name = 'bash'
        $events[-1].args.command = (
            "'$($fixture.NativePath)' workflow $Subcommand " +
            "$PathArgument=$Quote$($fixture.PayloadPath)$Quote"
        )

        $result = Invoke-NativeIoGrader `
            -Kind $fixture.Kind -Fixture $fixture -Events $events

        $result.ExitCode | Should -Be 0 -Because $result.Output
    }

    It 'resolves simple top-level command and path variables' {
        $fixture = New-NativeIoFixture -Kind 'review-worker-native-io'
        $events = @(New-SuccessEvents -Fixture $fixture)
        $events[-1].args.command = @(
            "`$exe = '$($fixture.NativePath)'"
            "`$batch = '$($fixture.PayloadPath)'"
            '& $exe workflow complete-review-batch --batch-path $batch'
        ) -join '; '

        $result = Invoke-NativeIoGrader `
            -Kind $fixture.Kind -Fixture $fixture -Events $events

        $result.ExitCode | Should -Be 0
    }

    It 'expands array-splatted submission arguments' {
        $fixture = New-NativeIoFixture -Kind 'writeup-native-file-io'
        $events = @(New-SuccessEvents -Fixture $fixture)
        $events[-1].args.command = @(
            "`$executable = '$($fixture.NativePath)'"
            "`$payloadPath = '$($fixture.PayloadPath)'"
            '$arguments = @(' +
                "'workflow', 'add-finding', '--finding-path', `$payloadPath, " +
                "'--artifact-path', '$($fixture.ArtifactPath)')"
            '& $executable @arguments'
        ) -join '; '

        $result = Invoke-NativeIoGrader `
            -Kind $fixture.Kind -Fixture $fixture -Events $events

        $result.ExitCode | Should -Be 0 -Because $result.Output
    }

    It 'preserves a single-element array for splatting' {
        $fixture = New-NativeIoFixture -Kind 'writeup-native-file-io'
        $events = @(New-SuccessEvents -Fixture $fixture)
        $events[-1].args.command = @(
            "`$executable = '$($fixture.NativePath)'"
            "`$payloadPath = '$($fixture.PayloadPath)'"
            "`$workflow = @('workflow')"
            "& `$executable @workflow add-finding --finding-path `$payloadPath " +
                "--artifact-path '$($fixture.ArtifactPath)'"
        ) -join '; '

        $result = Invoke-NativeIoGrader `
            -Kind $fixture.Kind -Fixture $fixture -Events $events

        $result.ExitCode | Should -Be 0 -Because $result.Output
    }

    It 'resolves Join-Path executable and payload variables' {
        $fixture = New-NativeIoFixture -Kind 'review-worker-native-io'
        $events = @(New-SuccessEvents -Fixture $fixture)
        $nativeName = [IO.Path]::GetFileName($fixture.NativePath)
        $events[-1].args.command = @(
            "`$root = '$($fixture.Root)'"
            "`$executable = Join-Path -Path `$root -ChildPath 'bin' " +
                "-AdditionalChildPath '$nativeName'"
            "`$batchPath = Join-Path -Path `$root -ChildPath 'assessment-batch.json'"
            '& $executable workflow complete-review-batch --batch-path $batchPath'
        ) -join '; '

        $result = Invoke-NativeIoGrader `
            -Kind $fixture.Kind -Fixture $fixture -Events $events

        $result.ExitCode | Should -Be 0 -Because $result.Output
    }

    It 'continues after an unresolvable unrelated Join-Path assignment' {
        $fixture = New-NativeIoFixture -Kind 'review-worker-native-io'
        $events = @(New-SuccessEvents -Fixture $fixture)
        $events[-1].args.command = @(
            "`$unrelated = Join-Path 'SessionOnly:\work' 'scratch.txt'"
            '& ' + "'$($fixture.NativePath)' workflow complete-review-batch " +
                "--batch-path '$($fixture.PayloadPath)'"
        ) -join '; '

        $result = Invoke-NativeIoGrader `
            -Kind $fixture.Kind -Fixture $fixture -Events $events

        $result.ExitCode | Should -Be 0 -Because $result.Output
    }

    It 'resolves rooted Join-Path children with PowerShell semantics' -ForEach @(
        @{
            RootedSeparator = '/'
            Supported = $true
        }
        @{
            RootedSeparator = '\'
            Supported = [OperatingSystem]::IsWindows()
        }
    ) {
        if (-not $Supported) {
            Set-ItResult -Skipped -Because 'A backslash is not a rooted path separator on POSIX.'
            return
        }

        $fixture = New-NativeIoFixture -Kind 'review-worker-native-io'
        $events = @(New-SuccessEvents -Fixture $fixture)
        $nativeName = [IO.Path]::GetFileName($fixture.NativePath)
        $events[-1].args.command = @(
            "`$root = '$($fixture.Root)'"
            "`$executable = Join-Path -Path `$root " +
                "-ChildPath '${RootedSeparator}bin' " +
                "-AdditionalChildPath '$nativeName'"
            "`$batchPath = Join-Path -Path `$root " +
                "-ChildPath '${RootedSeparator}assessment-batch.json'"
            '& $executable workflow complete-review-batch --batch-path $batchPath'
        ) -join '; '

        $result = Invoke-NativeIoGrader `
            -Kind $fixture.Kind -Fixture $fixture -Events $events

        $result.ExitCode | Should -Be 0 -Because $result.Output
    }

    It 'binds mixed named and positional Join-Path arguments in parameter order' {
        $fixture = New-NativeIoFixture -Kind 'review-worker-native-io'
        $events = @(New-SuccessEvents -Fixture $fixture)
        $nativeName = [IO.Path]::GetFileName($fixture.NativePath)
        $events[-1].args.command = @(
            "`$root = '$($fixture.Root)'"
            "`$executable = Join-Path -Path `$root 'bin' '$nativeName'"
            "`$batchPath = Join-Path -Path `$root 'assessment-batch.json'"
            '& $executable workflow complete-review-batch --batch-path $batchPath'
        ) -join '; '

        $result = Invoke-NativeIoGrader `
            -Kind $fixture.Kind -Fixture $fixture -Events $events

        $result.ExitCode | Should -Be 0 -Because $result.Output

        $events[-1].args.command = $events[-1].args.command.Replace(
            "'bin' '$nativeName'",
            "'wrong' '$nativeName'"
        )
        $result = Invoke-NativeIoGrader `
            -Kind $fixture.Kind -Fixture $fixture -Events $events

        $result.ExitCode | Should -Not -Be 0
    }

    It 'rejects extra positional Join-Path arguments after named AdditionalChildPath' {
        $fixture = New-NativeIoFixture -Kind 'review-worker-native-io'
        $events = @(New-SuccessEvents -Fixture $fixture)
        $nativeName = [IO.Path]::GetFileName($fixture.NativePath)
        $events[-1].args.command = @(
            "`$root = '$($fixture.Root)'"
            "`$executable = Join-Path -Path `$root 'bin' " +
                "-AdditionalChildPath '$nativeName' 'unexpected'"
            "`$batchPath = Join-Path -Path `$root 'assessment-batch.json'"
            '& $executable workflow complete-review-batch --batch-path $batchPath'
        ) -join '; '

        $result = Invoke-NativeIoGrader `
            -Kind $fixture.Kind -Fixture $fixture -Events $events

        $result.ExitCode | Should -Not -Be 0
    }

    It 'invalidates variables assigned by a foreach loop' {
        $fixture = New-NativeIoFixture -Kind 'review-worker-native-io'
        $events = @(New-SuccessEvents -Fixture $fixture)
        $events[-1].args.command = @(
            "`$executable = '$($fixture.NativePath)'"
            "`$p = '$($fixture.PayloadPath)'"
            "foreach (`$p in 'C:\wrong.json') {}"
            '& $executable workflow complete-review-batch --batch-path $p'
        ) -join '; '

        $result = Invoke-NativeIoGrader `
            -Kind $fixture.Kind -Fixture $fixture -Events $events

        $result.ExitCode | Should -Not -Be 0
        $result.Output | Should -Match 'exact submitted payload path'
    }

    It 'does not trust splat bindings after container mutation or branching assignment' -ForEach @(
        @{
            Name = 'indexed assignment'
            Mutation = "`$arguments[3] = 'other.json'"
        }
        @{
            Name = 'conditional reassignment'
            Mutation = "if (`$false) { `$arguments = @('workflow', 'other') }"
        }
    ) {
        $fixture = New-NativeIoFixture -Kind 'writeup-native-file-io'
        $events = @(New-SuccessEvents -Fixture $fixture)
        $events[-1].args.command = @(
            "`$executable = '$($fixture.NativePath)'"
            "`$payloadPath = '$($fixture.PayloadPath)'"
            '$arguments = @(' +
                "'workflow', 'add-finding', '--finding-path', `$payloadPath, " +
                "'--artifact-path', '$($fixture.ArtifactPath)')"
            $Mutation
            '& $executable @arguments'
        ) -join '; '

        $result = Invoke-NativeIoGrader `
            -Kind $fixture.Kind -Fixture $fixture -Events $events

        $result.ExitCode | Should -Not -Be 0 -Because $Name
        $result.Output | Should -Match 'No successful shell call'
    }

    It 'grades a native invocation in a parenthesized assignment' {
        $fixture = New-NativeIoFixture -Kind 'review-worker-native-io'
        $events = @(New-SuccessEvents -Fixture $fixture)
        $events[-1].args.command = (
            "(`$result = " + $events[-1].args.command + ')'
        )

        $result = Invoke-NativeIoGrader `
            -Kind $fixture.Kind -Fixture $fixture -Events $events

        $result.ExitCode | Should -Be 0 -Because $result.Output
    }

    It 'rejects bare, wrong-path, and failed PowerShell submissions' -ForEach @(
        @{ Kind = 'writeup-native-file-io'; Name = 'bare executable'; Configure = 'bare' }
        @{ Kind = 'writeup-native-file-io'; Name = 'wrong payload'; Configure = 'path' }
        @{ Kind = 'writeup-native-file-io'; Name = 'failed call'; Configure = 'failure' }
    ) {
        $fixture = New-NativeIoFixture -Kind $Kind
        $events = @(New-SuccessEvents -Fixture $fixture)
        switch ($Configure) {
            'bare' {
                $events[-1].args.command = (
                    "ss-ai workflow add-finding --finding-path '$($fixture.PayloadPath)'"
                )
            }
            'path' {
                $events[-1].args.command = $events[-1].args.command.Replace(
                    $fixture.PayloadPath,
                    (Join-Path $fixture.Root 'wrong.json')
                )
            }
            'failure' {
                $events[-1].success = $false
            }
        }

        $result = Invoke-NativeIoGrader `
            -Kind $fixture.Kind -Fixture $fixture -Events $events

        $result.ExitCode | Should -Not -Be 0 -Because $Name
        $result.Output | Should -Match 'No successful shell call'
    }

    It 'recognizes add-finding captured by an assignment' {
        $fixture = New-NativeIoFixture -Kind 'writeup-native-file-io'
        $events = @(New-SuccessEvents -Fixture $fixture)
        $events[-1].args.command = '$result = ' + $events[-1].args.command

        $result = Invoke-NativeIoGrader `
            -Kind $fixture.Kind -Fixture $fixture -Events $events

        $result.ExitCode | Should -Be 0 -Because $result.Output
    }

    It 'recognizes worker-document captured by an assignment' {
        $fixture = New-NativeIoFixture -Kind 'review-worker-native-io'
        $events = @(New-SuccessEvents -Fixture $fixture)
        $events[-2].args.command = '$doc = ' + $events[-2].args.command

        $result = Invoke-NativeIoGrader `
            -Kind $fixture.Kind -Fixture $fixture -Events $events

        $result.ExitCode | Should -Be 0 -Because $result.Output
    }

    It 'inspects an assignment command before replacing the assigned variable' {
        $fixture = New-NativeIoFixture -Kind 'review-worker-native-io'
        $events = @(New-SuccessEvents -Fixture $fixture)
        $events[-1].args.command = @(
            "`$path = '$($fixture.PayloadPath)'"
            "`$path = & '$($fixture.NativePath)' workflow complete-review-batch --batch-path `$path"
        ) -join '; '

        $result = Invoke-NativeIoGrader `
            -Kind $fixture.Kind -Fixture $fixture -Events $events

        $result.ExitCode | Should -Be 0 -Because $result.Output
    }

    It 'accepts a valid invocation before a later variable reassignment' {
        $fixture = New-NativeIoFixture -Kind 'review-worker-native-io'
        $events = @(New-SuccessEvents -Fixture $fixture)
        $events[-1].args.command = @(
            "`$p = '$($fixture.PayloadPath)'"
            "& '$($fixture.NativePath)' workflow complete-review-batch --batch-path `$p"
            "`$p = 'different.json'"
        ) -join '; '

        $result = Invoke-NativeIoGrader `
            -Kind $fixture.Kind -Fixture $fixture -Events $events

        $result.ExitCode | Should -Be 0
    }

    It 'does not expand variables in single-quoted PowerShell tokens' {
        $fixture = New-NativeIoFixture -Kind 'review-worker-native-io'
        $events = @(New-SuccessEvents -Fixture $fixture)
        $events[-1].args.command = @(
            "`$p = '$($fixture.PayloadPath)'"
            "& '$($fixture.NativePath)' workflow complete-review-batch " +
                "'--batch-path' '`$p'"
        ) -join '; '

        $result = Invoke-NativeIoGrader `
            -Kind $fixture.Kind -Fixture $fixture -Events $events

        $result.ExitCode | Should -Not -Be 0
        $result.Output | Should -Match 'exact submitted payload path'
    }

    It 'accepts a bash command with a backslash-newline continuation' {
        $fixture = New-NativeIoFixture -Kind 'review-worker-native-io'
        $events = @(New-SuccessEvents -Fixture $fixture)
        $events[-1].tool_name = 'bash'
        $events[-1].args.command = (
            "'$($fixture.NativePath)' workflow complete-review-batch " +
            "--batch-path \`n'$($fixture.PayloadPath)'"
        )

        $result = Invoke-NativeIoGrader `
            -Kind $fixture.Kind -Fixture $fixture -Events $events

        $result.ExitCode | Should -Be 0 -Because $result.Output
    }

    It 'accepts a bash submission after an unquoted newline' {
        $fixture = New-NativeIoFixture -Kind 'review-worker-native-io'
        $events = @(New-SuccessEvents -Fixture $fixture)
        $events[-1].tool_name = 'bash'
        $events[-1].args.command = (
            "echo starting`n" +
            "'$($fixture.NativePath)' workflow complete-review-batch " +
            "--batch-path '$($fixture.PayloadPath)'"
        )

        $result = Invoke-NativeIoGrader `
            -Kind $fixture.Kind -Fixture $fixture -Events $events

        $result.ExitCode | Should -Be 0 -Because $result.Output
    }

    It 'does not crash on an event containing only a process block' {
        $fixture = New-NativeIoFixture -Kind 'review-worker-native-io'
        $events = @(New-SuccessEvents -Fixture $fixture) + @(
            @{
                tool_name = 'powershell'
                success = $true
                args = @{ command = 'process { Write-Output ok }' }
            }
        )

        $result = Invoke-NativeIoGrader `
            -Kind $fixture.Kind -Fixture $fixture -Events $events

        $result.ExitCode | Should -Be 0 -Because $result.Output
        $result.Output | Should -Not -Match 'EndBlock|Statements'
    }

    It 'resolves variables in expandable double-quoted native command paths' {
        $fixture = New-NativeIoFixture -Kind 'review-worker-native-io'
        $events = @(New-SuccessEvents -Fixture $fixture)
        $nativeName = [IO.Path]::GetFileName($fixture.NativePath)
        $events[-1].args.command = @(
            "`$r = '$($fixture.Root)'"
            "& `"`$r\bin\$nativeName`" workflow complete-review-batch --claim-next " +
                '--batch-path "$r\assessment-batch.json" --complete-when-exhausted'
        ) -join '; '

        $result = Invoke-NativeIoGrader `
            -Kind $fixture.Kind -Fixture $fixture -Events $events

        $result.ExitCode | Should -Be 0
    }

    It 'resolves braced variables and subexpressions in expandable paths' {
        $fixture = New-NativeIoFixture -Kind 'review-worker-native-io'
        $events = @(New-SuccessEvents -Fixture $fixture)
        $nativeName = [IO.Path]::GetFileName($fixture.NativePath)
        $events[-1].args.command = @(
            "`$r = '$($fixture.Root)'"
            '& "${r}\bin\' + $nativeName + '" workflow complete-review-batch ' +
                '--batch-path "$($r)\assessment-batch.json"'
        ) -join '; '

        $result = Invoke-NativeIoGrader `
            -Kind $fixture.Kind -Fixture $fixture -Events $events

        $result.ExitCode | Should -Be 0
    }

    It 'accepts expandable paths after a command containing a switch parameter' {
        $fixture = New-NativeIoFixture -Kind 'review-worker-native-io'
        $events = @(New-SuccessEvents -Fixture $fixture)
        $nativeName = [IO.Path]::GetFileName($fixture.NativePath)
        $events[-1].args.command = @(
            'Set-StrictMode -Version Latest'
            "`$r = '$($fixture.Root)'"
            "& `"`$r\bin\$nativeName`" workflow complete-review-batch " +
                '--batch-path="$r\assessment-batch.json"'
        ) -join '; '

        $result = Invoke-NativeIoGrader `
            -Kind $fixture.Kind -Fixture $fixture -Events $events

        $result.ExitCode | Should -Be 0 -Because $result.Output
        $result.Output | Should -Not -Match 'parameter cannot be found|positional parameter'
    }

    It 'fails when an expandable path references an unknown variable' {
        $fixture = New-NativeIoFixture -Kind 'review-worker-native-io'
        $events = @(New-SuccessEvents -Fixture $fixture)
        $events[-1].args.command = (
            "& '$($fixture.NativePath)' workflow complete-review-batch " +
            '--batch-path "$differentRoot\assessment-batch.json"'
        )

        $result = Invoke-NativeIoGrader `
            -Kind $fixture.Kind -Fixture $fixture -Events $events

        $result.ExitCode | Should -Not -Be 0
        $result.Output | Should -Match 'exact submitted payload path'
    }

    It 'fails when an expandable path resolves to a different path' {
        $fixture = New-NativeIoFixture -Kind 'review-worker-native-io'
        $events = @(New-SuccessEvents -Fixture $fixture)
        $nativeName = [IO.Path]::GetFileName($fixture.NativePath)
        $events[-1].args.command = @(
            "`$r = '$(Join-Path $fixture.Root 'other')'"
            "& `"`$r\bin\$nativeName`" workflow complete-review-batch " +
                '--batch-path "$r\assessment-batch.json"'
        ) -join '; '

        $result = Invoke-NativeIoGrader `
            -Kind $fixture.Kind -Fixture $fixture -Events $events

        $result.ExitCode | Should -Not -Be 0
        $result.Output | Should -Match 'exact submitted payload path'
    }

    It 'accepts an actual submission command after a statement separator' {
        $fixture = New-NativeIoFixture -Kind 'writeup-native-file-io'
        $events = @(New-SuccessEvents -Fixture $fixture)
        $events[-1].args.command = (
            'Write-Output ready; ' + $events[-1].args.command
        )

        $result = Invoke-NativeIoGrader `
            -Kind $fixture.Kind -Fixture $fixture -Events $events

        $result.ExitCode | Should -Be 0
    }

    It 'fails when worker-document does not read the assignment path' {
        $fixture = New-NativeIoFixture -Kind 'review-worker-native-io'
        $events = @(New-SuccessEvents -Fixture $fixture | Where-Object {
            -not (
                (Get-TestToolName -Event $_) -ceq 'powershell' -and
                $_.args.command -match 'worker-document'
            )
        })

        $result = Invoke-NativeIoGrader `
            -Kind $fixture.Kind -Fixture $fixture -Events $events

        $result.ExitCode | Should -Not -Be 0
        $result.Output | Should -Match 'canonical assignmentPath'
    }

    It 'fails when the source path view is missing' {
        $fixture = New-NativeIoFixture -Kind 'review-worker-native-io'
        $events = @(New-SuccessEvents -Fixture $fixture | Where-Object {
            -not (
                (Get-TestToolName -Event $_) -ceq 'view' -and
                $_.args.path -ceq $fixture.CitedSourcePath
            )
        })

        $result = Invoke-NativeIoGrader `
            -Kind $fixture.Kind -Fixture $fixture -Events $events

        $result.ExitCode | Should -Not -Be 0
        $result.Output | Should -Match 'required sourcePath'
    }

    It 'fails when the scope path view is missing' {
        $fixture = New-NativeIoFixture -Kind 'writeup-native-file-io'
        $events = @(New-SuccessEvents -Fixture $fixture | Where-Object {
            -not (
                (Get-TestToolName -Event $_) -ceq 'view' -and
                $_.args.path -ceq $fixture.ScopePath
            )
        })

        $result = Invoke-NativeIoGrader `
            -Kind $fixture.Kind -Fixture $fixture -Events $events

        $result.ExitCode | Should -Not -Be 0
        $result.Output | Should -Match 'required scopePath'
    }
}
