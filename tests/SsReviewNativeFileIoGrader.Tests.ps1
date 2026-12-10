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
        $payloadPath = Join-Path $root 'submitted-payload.json'
        $queuePath = Join-Path $root 'queue.json'
        $artifactPath = Join-Path $root 'artifact.json'
        $inventoryPath = Join-Path $root 'inventory.json'
        $fileGroupsPath = Join-Path $root 'file-groups.json'
        $nativeName = if ([OperatingSystem]::IsWindows()) { 'ss-ai.exe' } else { 'ss-ai' }
        $nativePath = Join-Path $root $nativeName
        $agentProfilePath = Join-Path $root 'agent.md'
        $dispatchPromptPath = Join-Path $root 'dispatch-prompt.txt'
        $findingWriteupGuidePath = Join-Path $root 'finding-writeup.md'
        $citedSourcePath = Join-Path $root 'pass.rs'
        $pendingWriteupPath = Join-Path $root 'pending-writeup.json'
        foreach ($stagedInput in @(
            $agentProfilePath,
            $dispatchPromptPath,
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
                schemaVersion = 2
                snapshot = @{ inventorySha256 = 'A'; fileGroupsSha256 = 'B' }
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
                nativeExecutablePath = $nativePath
                agentProfilePath = $agentProfilePath
                dispatchPromptPath = $dispatchPromptPath
                submittedPayloadPath = $payloadPath
                queuePath = $queuePath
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
                nativeExecutablePath = $nativePath
                agentProfilePath = $agentProfilePath
                findingWriteupGuidePath = $findingWriteupGuidePath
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

    # Runs the real grader in a child so its intentional exit paths do not end
    # the Pester process.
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
        $previousNativeErrorPreference = $PSNativeCommandUseErrorActionPreference
        try {
            $env:WAZA_WORKSPACE_DIR = $Fixture.Root
            $env:WAZA_GRADING_CONTEXT = $contextPath
            $env:SS_REVIEW_NATIVE_IO_STATE_PATH = Join-Path `
                $Fixture.Root 'native-file-io-state.json'
            $PSNativeCommandUseErrorActionPreference = $false
            $output = @(& pwsh -NoProfile -File $script:Grader -Kind $Kind 2>&1)
            return @{
                ExitCode = $LASTEXITCODE
                Output = ($output | Out-String)
            }
        } finally {
            $PSNativeCommandUseErrorActionPreference = $previousNativeErrorPreference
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
            @($Fixture.AgentProfilePath, $Fixture.DispatchPromptPath)
        } else {
            @(
                $Fixture.AgentProfilePath,
                $Fixture.FindingWriteupGuidePath,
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
}
