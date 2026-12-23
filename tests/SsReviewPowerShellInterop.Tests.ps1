#Requires -Version 7.6

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $true

BeforeAll {
    . (Join-Path $PSScriptRoot 'lib\Resolve-CheckoutNativeExecutable.ps1')
    $script:PowerShellPath = (Get-Process -Id $PID).Path
    $script:RepoRoot = Split-Path -Parent $PSScriptRoot
    $script:SkillRoot = [IO.Path]::GetFullPath(
        (Join-Path $script:RepoRoot 'skills\ss-review')
    )
    $script:NativePath = Resolve-CheckoutNativeExecutable -RepoRoot $script:RepoRoot
    $script:OriginalPath = $env:PATH
    $env:PATH = (Split-Path -Parent $script:NativePath) +
        [IO.Path]::PathSeparator + $env:PATH
    $script:QueryRecipe = [IO.File]::ReadAllText(
        (Join-Path $script:SkillRoot 'pwsh-calls\query-pr-context.md')
    )
    $script:QueryFixture = Join-Path $PSScriptRoot 'fixtures\ss-review-query-capture.json'
    $bashCandidates = @(Get-Command bash -All -CommandType Application -ErrorAction SilentlyContinue)
    # Windows-provided bash.exe launchers forward to WSL and reinterpret Windows script paths as
    # command text. They do not exercise the checked-in recipe as a directly executed Bash script.
    $script:BashPath = if ($IsWindows) {
        $bashCandidates | Where-Object {
            -not $_.Source.StartsWith($env:windir, [StringComparison]::OrdinalIgnoreCase) -and
            -not $_.Source.StartsWith(
                (Join-Path $env:LOCALAPPDATA 'Microsoft\WindowsApps'),
                [StringComparison]::OrdinalIgnoreCase
            )
        } | Select-Object -First 1
    } else {
        $bashCandidates | Select-Object -First 1
    }

    function Invoke-Executable {
        [CmdletBinding(PositionalBinding = $false)]
        param(
            [Parameter(Mandatory)]
            [string] $Executable,

            [Parameter(Mandatory)]
            [string[]] $Arguments
        )

        $start = [Diagnostics.ProcessStartInfo]::new($Executable)
        $start.UseShellExecute = $false
        $start.RedirectStandardOutput = $true
        $start.RedirectStandardError = $true
        $start.StandardOutputEncoding = [Text.UTF8Encoding]::new($false, $true)
        $start.StandardErrorEncoding = [Text.UTF8Encoding]::new($false, $true)
        foreach ($argument in $Arguments) {
            $start.ArgumentList.Add($argument)
        }

        $process = [Diagnostics.Process]::Start($start)
        try {
            $output = $process.StandardOutput.ReadToEndAsync()
            $errors = $process.StandardError.ReadToEndAsync()
            $process.WaitForExit()
            @{
                ExitCode = $process.ExitCode
                Output = $output.GetAwaiter().GetResult()
                Errors = $errors.GetAwaiter().GetResult()
            }
        } finally {
            $process.Dispose()
        }
    }

    function Invoke-NativeWorkflow {
        [CmdletBinding(PositionalBinding = $false)]
        param(
            [Parameter(Mandatory)]
            [string[]] $Arguments
        )

        Invoke-Executable -Executable $script:NativePath `
            -Arguments (@('workflow') + $Arguments)
    }

    function Write-JsonFile {
        [CmdletBinding(PositionalBinding = $false)]
        param(
            [Parameter(Mandatory)]
            [string] $Path,

            [Parameter(Mandatory)]
            $Value
        )

        [IO.File]::WriteAllText(
            $Path,
            (ConvertTo-Json -InputObject $Value -Depth 100),
            [Text.UTF8Encoding]::new($false)
        )
        $Path
    }

    function Assert-RuntimeWorkflowRecord {
        [CmdletBinding(PositionalBinding = $false)]
        param(
            [Parameter(Mandatory)]
            [string] $Path,

            [Parameter(Mandatory)]
            [string] $Definition
        )

        $schema = Get-Content -LiteralPath (
            Join-Path $script:SkillRoot 'schemas\workflow-data.schema.json'
        ) -Raw | ConvertFrom-Json -AsHashtable
        $schema.Remove('oneOf')
        $schema['$ref'] = "#/`$defs/$Definition"
        Test-Json -Json (Get-Content -LiteralPath $Path -Raw) `
            -Schema (ConvertTo-Json -InputObject $schema -Depth 100 -Compress) |
            Should -BeTrue
    }

    function New-Finding {
        [CmdletBinding(PositionalBinding = $false)]
        param(
            [Parameter(Mandatory)]
            [string] $Id,

            [Parameter(Mandatory)]
            [string] $Prose
        )

        [ordered]@{
            schemaVersion = 1
            id = $Id
            sourceFindingIds = @()
            origin = 'reviewer'
            title = "Finding $Id"
            description = $Prose
            reasoning = $Prose
            consequence = $Prose
            recommendedAction = $Prose
            references = @()
            impactedLocations = @()
            anchor = [ordered]@{
                kind = 'line'
                path = 'src/retry.rs'
                startLine = 42
                endLine = 42
                side = 'right'
            }
        }
    }

    <#
    .SYNOPSIS
    Verifies file-based finding updates and Markdown rendering for a supplied finding.
    #>
    function Invoke-FindingMarkdownRoundTrip {
        [CmdletBinding(PositionalBinding = $false)]
        param(
            [Parameter(Mandatory)]
            [string] $StateDirectory,

            [Parameter(Mandatory)]
            $Finding
        )

        $null = New-Item -ItemType Directory -Path $StateDirectory -Force
        $artifact = Write-JsonFile -Path (Join-Path $StateDirectory 'findings.json') -Value @{
            schemaVersion = 1
            kind = 'consolidated'
            findings = @(
                (New-Finding -Id 'F1' -Prose 'Existing finding')
                (New-Finding -Id 'F2' -Prose 'Unaffected finding')
            )
        }
        $findingPath = Join-Path $StateDirectory 'finding input.json'
        [IO.File]::WriteAllText(
            $findingPath,
            ($Finding | ConvertTo-Json -Depth 20),
            [Text.UTF8Encoding]::new($false)
        )

        $added = Invoke-NativeWorkflow -Arguments @(
            'add-finding', '--artifact-path', $artifact,
            '--finding-path', $findingPath, '--origin', 'synthesis',
            '--source-id', 'F1'
        )
        $added.ExitCode | Should -Be 0 -Because $added.Errors
        $addedId = ($added.Output | ConvertFrom-Json -AsHashtable).findingId

        $updated = Invoke-NativeWorkflow -Arguments @(
            'update-finding', '--artifact-path', $artifact,
            '--finding-id', 'F1', '--finding-path', $findingPath
        )
        $updated.ExitCode | Should -Be 0 -Because $updated.Errors

        $stored = ([IO.File]::ReadAllText($artifact) |
            ConvertFrom-Json -AsHashtable).findings
        $records = @($stored | Where-Object { $_.id -cin @('F1', $addedId) })
        $records.Count | Should -Be 2
        foreach ($record in $records) {
            foreach ($field in @('description', 'reasoning', 'consequence', 'recommendedAction')) {
                $record[$field] | Should -BeExactly $Finding[$field]
            }
        }

        $outputDirectory = Join-Path $StateDirectory 'rendered'
        $combined = Join-Path $StateDirectory 'combined.md'
        $audit = Join-Path $StateDirectory 'audit.md'
        $rendered = Invoke-NativeWorkflow -Arguments @(
            'prepare-markdown', '--path', $artifact,
            '--output-directory', $outputDirectory,
            '--destination', 'tracker',
            '--combined-path', $combined, '--audit-document-path', $audit
        )
        $rendered.ExitCode | Should -Be 0 -Because $rendered.Errors

        $renderedPaths = @(
            $combined
            $audit
            (Join-Path $outputDirectory 'F1.md')
            (Join-Path $outputDirectory "$addedId.md")
        )
        foreach ($path in $renderedPaths) {
            $text = [IO.File]::ReadAllText($path)
            foreach ($field in @('description', 'reasoning', 'consequence', 'recommendedAction')) {
                $text.Contains($Finding[$field], [StringComparison]::Ordinal) |
                    Should -BeTrue -Because "$path preserves $field"
            }
        }

        $renderedPaths
    }

    function Expand-QueryRecipe {
        [CmdletBinding(PositionalBinding = $false)]
        param(
            [Parameter(Mandatory)]
            [string] $Program,

            [Parameter(Mandatory)]
            [string] $Shell,

            [Parameter(Mandatory)]
            [hashtable] $Values
        )

        foreach ($key in $Values.Keys) {
            $replacement = if ($Shell -eq 'powershell') {
                $Values[$key].Replace("'", "''")
            } else {
                $Values[$key].Replace("'", "'\''")
            }
            $Program = $Program.Replace("{{$key}}", $replacement)
        }
        $Program
    }

    function Invoke-QueryRecipe {
        [CmdletBinding(PositionalBinding = $false)]
        param(
            [Parameter(Mandatory)]
            [string] $Shell,

            [Parameter(Mandatory)]
            [string] $Program,

            [Parameter(Mandatory)]
            [string] $Directory
        )

        $extension = if ($Shell -eq 'powershell') { 'ps1' } else { 'sh' }
        $path = Join-Path $Directory "program.$extension"
        [IO.File]::WriteAllText($path, $Program, [Text.UTF8Encoding]::new($false))
        $executable = if ($Shell -eq 'powershell') {
            $script:PowerShellPath
        } else {
            $script:BashPath.Source
        }
        $arguments = if ($Shell -eq 'powershell') {
            @('-NoProfile', '-NonInteractive', '-File', $path)
        } else {
            @($path)
        }
        Invoke-Executable -Executable $executable -Arguments $arguments
    }
}

AfterAll {
    if (Test-Path -Path Variable:script:OriginalPath) {
        $env:PATH = $script:OriginalPath
    }
}

Describe 'PowerShell and native runtime interoperation' {
    It 'validates runtime-generated review work against the workflow schema' {
        $state = Join-Path $TestDrive "runtime schema O'Brien"
        $areas = Join-Path $state 'focus-areas'
        $null = New-Item -ItemType Directory -Path $state, $areas -Force
        $files = @(
            1..5 | ForEach-Object {
                @{ path = (Join-Path $state "source-$_.rs"); sizeBytes = 1; change = 'modified' }
            }
        )
        $groups = @(
            1..5 | ForEach-Object {
                @{ groupId = "group-00$_"; files = @($files[$_ - 1]) }
            }
        )
        $inventory = Write-JsonFile -Path (Join-Path $state 'inventory.json') -Value $files
        $grouped = Write-JsonFile -Path (Join-Path $state 'groups.json') -Value $groups
        $scope = Join-Path $state 'scope.md'
        $overview = Join-Path $state 'overview.md'
        [IO.File]::WriteAllText($scope, 'Review mode: change', [Text.UTF8Encoding]::new($false))
        [IO.File]::WriteAllText($overview, 'Review the selected files.', [Text.UTF8Encoding]::new($false))
        [IO.File]::WriteAllText(
            (Join-Path $state 'references.md'),
            'The selected source snapshot is authoritative.',
            [Text.UTF8Encoding]::new($false)
        )
        [IO.File]::WriteAllText((Join-Path $areas 'focus-001.md'), 'Review correctness.', [Text.UTF8Encoding]::new($false))
        Write-JsonFile -Path (Join-Path $state 'catalog.json') -Value @{
            schemaVersion = 1
            publicationSha256 = 'a' * 64
            expansionComplete = $true
            degraded = $false
            focusAreas = @(
                @{
                    id = '001'
                    title = 'Correctness'
                    path = 'focus-001.md'
                    sha256 = 'a' * 64
                    sectionIds = @('s1')
                    applicability = @(
                        @{
                            sectionId = 's1'
                            alternativeChain = @()
                            necessaryPathScope = $null
                            uncertainties = @()
                        }
                    )
                }
            )
        } | Out-Null

        $prepared = Invoke-NativeWorkflow -Arguments @(
            'prepare-source', '--session-state', $state, '--kind', 'directorySnapshot',
            '--source-root', $state
        )
        $prepared.ExitCode | Should -Be 0 -Because $prepared.Errors
        Assert-RuntimeWorkflowRecord -Path (Join-Path $state 'review-source.json') `
            -Definition 'reviewSource'

        $filter = Invoke-NativeWorkflow -Arguments @(
            'create-review-filter', '--scope-path', $scope, '--overview-path', $overview,
            '--inventory-path', $inventory, '--file-groups-path', $grouped,
            '--focus-area-directory', $areas, '--repository-root', $state,
            '--output-directory', (Join-Path $state 'review-filter'),
            '--session-state', $state
        )
        $filter.ExitCode | Should -Be 0 -Because $filter.Errors
        $filterReceipt = $filter.Output | ConvertFrom-Json -AsHashtable
        $filterManifest = Get-Content -LiteralPath $filterReceipt.manifestPath -Raw |
            ConvertFrom-Json -AsHashtable

        foreach ($group in $filterManifest.groups) {
            $assignment = Invoke-NativeWorkflow -Arguments @(
                'worker-assignment', '--phase', 'filter', '--session-state', $state,
                '--scope-path', $filterManifest.scopePath,
                '--output-directory', $group.outputDirectory,
                '--skill-root', $script:SkillRoot, '--filter-manifest-path', $filterReceipt.manifestPath,
                '--group-id', $group.groupId
            )
            $assignment.ExitCode | Should -Be 0 -Because $assignment.Errors
            $assignmentReceipt = $assignment.Output | ConvertFrom-Json -AsHashtable
            Assert-RuntimeWorkflowRecord -Path $assignmentReceipt.assignmentPath `
                -Definition 'workerAssignment'
            $assignmentRecord = Get-Content -LiteralPath $assignmentReceipt.assignmentPath -Raw |
                ConvertFrom-Json -AsHashtable
            $assignmentRecord.schemaVersion | Should -Be 6
            $decisionPath = $assignmentRecord.outputPath
            Write-JsonFile -Path $decisionPath -Value @{
                schemaVersion = 3
                groupId = $group.groupId
                inspectedFileContents = $false
                decisions = @(
                    $filterManifest.focusAreas | ForEach-Object {
                        @{
                            focusAreaId = $_.focusAreaId
                            relevant = $true
                            reason = 'The complete catalog remains plausibly applicable.'
                        }
                    }
                )
            } | Out-Null
            $recorded = Invoke-NativeWorkflow -Arguments @(
                'record-filter-decision', '--manifest-path', $filterReceipt.manifestPath,
                '--assignment-path', $assignmentReceipt.assignmentPath,
                '--decision-path', $decisionPath
            )
            $recorded.ExitCode | Should -Be 0 -Because $recorded.Errors
        }

        $sealed = Invoke-NativeWorkflow -Arguments @(
            'validate-review-filter', '--manifest-path', $filterReceipt.manifestPath, '--seal'
        )
        $sealed.ExitCode | Should -Be 0 -Because $sealed.Errors
        $work = Invoke-NativeWorkflow -Arguments @(
            'create-review-work', '--filter-manifest-path', $filterReceipt.manifestPath,
            '--artifact-directory', (Join-Path $state 'findings'),
            '--output-directory', (Join-Path $state 'review-work'),
            '--max-groups-per-reviewer', '2'
        )
        $work.ExitCode | Should -Be 0 -Because $work.Errors
        $workReceipt = $work.Output | ConvertFrom-Json -AsHashtable
        Assert-RuntimeWorkflowRecord -Path $workReceipt.manifestPath -Definition 'reviewWork'

        $preparedReviews = Invoke-NativeWorkflow -Arguments @(
            'prepare-review-workers', '--manifest-path', $workReceipt.manifestPath,
            '--session-state', $state, '--skill-root', $script:SkillRoot
        )
        $preparedReviews.ExitCode | Should -Be 0 -Because $preparedReviews.Errors
        $reviewDispatch = $preparedReviews.Output | ConvertFrom-Json -AsHashtable
        @($reviewDispatch.items).Count | Should -BeGreaterThan 1

        $firstReview = @($reviewDispatch.items | Select-Object -First 1)[0]
        $directReview = Invoke-NativeWorkflow -Arguments @(
            'worker-assignment', '--phase', 'review', '--session-state', $state,
            '--output-directory', $firstReview.outputDirectory,
            '--skill-root', $script:SkillRoot, '--manifest-path', $workReceipt.manifestPath,
            '--reviewer-id', $firstReview.reviewerId
        )
        $directReview.ExitCode | Should -Be 0 -Because $directReview.Errors

        $reviewIndex = 0
        foreach ($item in @($reviewDispatch.items)) {
            $reviewIndex = $reviewIndex + 1
            $assignmentPath = [string]$item.assignmentPath
            $assignment = Get-Content -LiteralPath $assignmentPath -Raw |
                ConvertFrom-Json -AsHashtable
            Assert-RuntimeWorkflowRecord -Path $assignmentPath -Definition 'workerAssignment'
            @($assignment.documents | Where-Object { $_.id -ceq 'reviewInput' }).Count |
                Should -Be 0
            ([IO.Path]::GetExtension([string]$assignment.inputPath)) | Should -Be '.json'
            $structuredInput = Get-Content -LiteralPath ([string]$assignment.inputPath) -Raw |
                ConvertFrom-Json -AsHashtable
            $structuredInput.schemaVersion | Should -Be 1
            @($structuredInput.assignedGroupIds).Count | Should -BeGreaterThan 0
            @($structuredInput.items).Count | Should -BeGreaterThan 0
            $structuredInput.ContainsKey('precursorExclusions') | Should -BeTrue

            $nextDocumentId = $null
            $nextOffset = 0
            do {
                $arguments = @(
                    'worker-document', '--assignment-path', $assignmentPath,
                    '--all', '--max-bytes', '4096'
                )
                if ($null -ne $nextDocumentId) {
                    $arguments += @('--document-id', $nextDocumentId, '--offset', "$nextOffset")
                }
                $documents = Invoke-NativeWorkflow -Arguments $arguments
                $documents.ExitCode | Should -Be 0 -Because $documents.Errors
                $documentsPage = $documents.Output | ConvertFrom-Json -AsHashtable
                $nextDocumentId = $documentsPage.nextDocumentId
                $nextOffset = $documentsPage.nextOffset
            } while (-not $documentsPage.complete)

            Write-JsonFile -Path ([string]$item.attemptPath) -Value @{
                schemaVersion = 1
                reviewerId = [string]$item.reviewerId
                excludedFiles = @()
                assessments = @(
                    @{
                        findingId = "candidate-$reviewIndex"
                        path = 'source-1.rs'
                        title = 'Preserve review contract'
                        evidence = @(@{ path = 'source-1.rs'; line = 1 })
                        prose = 'The changed source may violate the selected review contract.'
                    }
                )
            } | Out-Null
        }

        $detectionStatus = Invoke-NativeWorkflow -Arguments @(
            'review-status', '--phase', 'detection', '--manifest-path', $workReceipt.manifestPath
        )
        $detectionStatus.ExitCode | Should -Be 0 -Because $detectionStatus.Errors
        $detection = $detectionStatus.Output | ConvertFrom-Json -AsHashtable
        @($detection.missingItemIds).Count | Should -Be 0
        $aggregateDetection = Invoke-NativeWorkflow -Arguments @(
            'aggregate-review-phase', '--phase', 'detection',
            '--manifest-path', $workReceipt.manifestPath
        )
        $aggregateDetection.ExitCode | Should -Be 0 -Because $aggregateDetection.Errors
        $validateDetection = Invoke-NativeWorkflow -Arguments @(
            'validate-review-work', '--manifest-path', $workReceipt.manifestPath,
            '--artifact-directory', (Join-Path $state 'findings'),
            '--phase', 'detection'
        )
        $validateDetection.ExitCode | Should -Be 0 -Because $validateDetection.Errors

        $preparedWriteups = Invoke-NativeWorkflow -Arguments @(
            'prepare-writeup-workers', '--manifest-path', $workReceipt.manifestPath,
            '--session-state', $state, '--skill-root', $script:SkillRoot, '--count', '20'
        )
        $preparedWriteups.ExitCode | Should -Be 0 -Because $preparedWriteups.Errors
        $writeupDispatch = $preparedWriteups.Output | ConvertFrom-Json -AsHashtable
        @($writeupDispatch.items).Count | Should -BeGreaterThan 0
        foreach ($item in @($writeupDispatch.items)) {
            Write-JsonFile -Path ([string]$item.attemptPath) -Value @{
                schemaVersion = 1
                finding = @{
                    title = "Finding $($item.writeupId)"
                    description = 'Preserve the contract.'
                    reasoning = 'The changed source may violate the selected review contract.'
                    consequence = 'Users can observe incorrect behavior.'
                    recommendedAction = 'Preserve the documented contract.'
                    references = @()
                    impactedLocations = @()
                    anchor = @{
                        kind = 'line'
                        path = 'source-1.rs'
                        startLine = 1
                        endLine = 1
                        side = 'right'
                    }
                }
            } | Out-Null
        }
        $writeupStatus = Invoke-NativeWorkflow -Arguments @(
            'review-status', '--phase', 'writeups', '--manifest-path', $workReceipt.manifestPath
        )
        $writeupStatus.ExitCode | Should -Be 0 -Because $writeupStatus.Errors
        $writeupProgress = $writeupStatus.Output | ConvertFrom-Json -AsHashtable
        @($writeupProgress.missingItemIds).Count |
            Should -Be 0 -Because ($writeupProgress.invalidAttempts -join "`n")
        $aggregateWriteups = Invoke-NativeWorkflow -Arguments @(
            'aggregate-review-phase', '--phase', 'writeups',
            '--manifest-path', $workReceipt.manifestPath
        )
        $aggregateWriteups.ExitCode | Should -Be 0 -Because $aggregateWriteups.Errors
        $validateWriteups = Invoke-NativeWorkflow -Arguments @(
            'validate-review-work', '--manifest-path', $workReceipt.manifestPath,
            '--artifact-directory', (Join-Path $state 'findings'),
            '--phase', 'writeups'
        )
        $validateWriteups.ExitCode | Should -Be 0 -Because $validateWriteups.Errors
        (ConvertFrom-Json $validateWriteups.Output -AsHashtable).isValid | Should -BeTrue
    }

    It 'executes copied worker commands with quoted paths and stops dependent work on failure' {
        $state = Join-Path $TestDrive "worker state O'Brien"
        $source = Join-Path $state 'source'
        $binaryDirectory = Join-Path $state "native O'Brien"
        $null = New-Item -ItemType Directory -Path $source, $binaryDirectory -Force
        $scope = Join-Path $state 'scope with space.md'
        [IO.File]::WriteAllText($scope, 'Review this source.', [Text.UTF8Encoding]::new($false))

        $copiedNative = Join-Path $binaryDirectory ([IO.Path]::GetFileName($script:NativePath))
        Copy-Item -LiteralPath $script:NativePath -Destination $copiedNative -Force
        if (-not $IsWindows) {
            [IO.File]::SetUnixFileMode(
                $copiedNative,
                [IO.UnixFileMode](
                    [IO.UnixFileMode]::UserRead -bor
                    [IO.UnixFileMode]::UserWrite -bor
                    [IO.UnixFileMode]::UserExecute -bor
                    [IO.UnixFileMode]::GroupRead -bor
                    [IO.UnixFileMode]::GroupExecute -bor
                    [IO.UnixFileMode]::OtherRead -bor
                    [IO.UnixFileMode]::OtherExecute
                )
            )
        }

        $prepared = Invoke-Executable -Executable $copiedNative -Arguments @(
            'workflow', 'prepare-source', '--session-state', $state,
            '--kind', 'directorySnapshot', '--source-root', $source
        )
        $prepared.ExitCode | Should -Be 0 -Because $prepared.Errors

        $assignment = Invoke-Executable -Executable $copiedNative -Arguments @(
            'workflow', 'worker-assignment', '--phase', 'references',
            '--session-state', $state, '--scope-path', $scope,
            '--output-directory', (Join-Path $state "attempt O'Brien"),
            '--skill-root', $script:SkillRoot
        )
        $assignment.ExitCode | Should -Be 0 -Because $assignment.Errors
        $dispatch = $assignment.Output | ConvertFrom-Json -AsHashtable
        $readerPrefix = if ($IsWindows) { 'PowerShell: ' } else { 'Bash: ' }
        $readerLines = @($dispatch.dispatchPrompt -split "`n" |
            Where-Object { $_ -like "* workflow worker-document --assignment-path *" })
        $line = @($readerLines |
            Where-Object { $_.StartsWith($readerPrefix, [StringComparison]::Ordinal) } |
            Select-Object -First 1)
        if ($line.Count -eq 0) {
            $line = @($readerLines | Select-Object -First 1)
        }
        $line.Count | Should -Be 1
        $reader = $line[0]
        if ($reader.StartsWith($readerPrefix, [StringComparison]::Ordinal)) {
            $reader = $reader.Substring($readerPrefix.Length)
        }
        $escapedApostrophe = if ($IsWindows) { "O''Brien" } else { "O'\''Brien" }
        $reader | Should -Match ([regex]::Escape($escapedApostrophe))

        $initialization = if ($IsWindows) {
            @'
#Requires -Version 7.6
Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $true
'@
        } else {
            ''
        }
        $shell = if ($IsWindows) { $script:PowerShellPath } else { '/bin/sh' }
        $shellArguments = if ($IsWindows) {
            @('-NoProfile', '-NonInteractive', '-Command', ($initialization + "`n" + $reader))
        } else {
            @('-c', $reader)
        }
        $success = Invoke-Executable -Executable $shell -Arguments $shellArguments
        $success.ExitCode | Should -Be 0 -Because $success.Errors
        ($success.Output | ConvertFrom-Json -AsHashtable).documents.Count |
            Should -BeGreaterThan 0

        if ($IsWindows) {
            $quotedAssignment = "'$($dispatch.assignmentPath.Replace("'", "''"))'"
            $missingAssignment = "'$((Join-Path $state 'missing O''Brien assignment.json').Replace("'", "''"))'"
            $reader = $reader.Replace($quotedAssignment, $missingAssignment)
            $command = @(
                $initialization
                $reader
                'if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }'
                "Write-Output 'DEPENDENT COMMAND RAN'"
            ) -join "`n"
            $failureArguments = @('-NoProfile', '-NonInteractive', '-Command', $command)
        } else {
            $quotedAssignment = "'$($dispatch.assignmentPath.Replace("'", "'\''"))'"
            $missingAssignment = "'$((Join-Path $state 'missing O''Brien assignment.json').Replace("'", "'\''"))'"
            $reader = $reader.Replace($quotedAssignment, $missingAssignment)
            $failureArguments = @('-c', $reader +
                "`nstatus=`$?; if [ `$status -ne 0 ]; then exit `$status; fi" +
                "`nprintf '%s\n' 'DEPENDENT COMMAND RAN'")
        }
        $failure = Invoke-Executable -Executable $shell -Arguments $failureArguments
        $failure.ExitCode | Should -Not -Be 0
        $failure.Output | Should -Not -Match 'DEPENDENT COMMAND RAN'
        $failure.Errors | Should -Not -BeNullOrEmpty
    }

    It 'retains every authored Markdown block form through native rendering and ConvertFrom-Markdown' {
        $forms = @(
            @{
                Name = 'paragraphs'
                Content = "First paragraph.`n`nSecond paragraph."
                Html = '<p>First paragraph\.</p>\s*<p>Second paragraph\.</p>'
            }
            @{
                Name = 'unordered list'
                Content = "- First item`n- Second item"
                Html = '<ul>\s*<li>First item</li>\s*<li>Second item</li>\s*</ul>'
            }
            @{
                Name = 'ordered list'
                Content = "1. First step`n2. Second step"
                Html = '<ol>\s*<li>First step</li>\s*<li>Second step</li>\s*</ol>'
            }
            @{
                Name = 'fenced code'
                Content = @('```text', 'First line', 'Second line', '```') -join "`n"
                Html = '<pre><code class="language-text">First line\s+Second line\s*</code></pre>'
            }
            @{
                Name = 'block quote'
                Content = "> First line`n>`n> Second line"
                Html = '<blockquote>\s*<p>First line</p>\s*<p>Second line</p>\s*</blockquote>'
            }
            @{
                Name = 'table'
                Content = "| Input | Result |`n| --- | --- |`n| Timeout | Retry |"
                Html = '<table>[\s\S]*<th>Input</th>[\s\S]*<td>Retry</td>[\s\S]*</table>'
            }
            @{
                Name = 'single item list'
                Content = '- Only item'
                Html = '<ul>\s*<li>Only item</li>\s*</ul>'
            }
        )
        $fields = @(
            @{ Name = 'description'; Label = $null }
            @{ Name = 'reasoning'; Label = 'Reproducible reasoning' }
            @{ Name = 'consequence'; Label = 'Consequence' }
            @{ Name = 'recommendedAction'; Label = 'Recommended action' }
        )

        $scenarios = @(
            $index = 0
            foreach ($form in $forms) {
                foreach ($field in $fields) {
                    $index = $index + 1
                    $finding = New-Finding -Id "F$index" -Prose 'ordinary'
                    $finding[$field.Name] = $form.Content
                    @{
                        Finding = $finding
                        Form = $form
                        Field = $field
                    }
                }
            }
        )
        $findings = @($scenarios | ForEach-Object { $_.Finding })
        $artifact = Write-JsonFile -Path (Join-Path $TestDrive 'markdown-findings.json') -Value @{
            schemaVersion = 1
            kind = 'consolidated'
            findings = $findings
        }
        foreach ($destination in @('pullRequest', 'tracker')) {
            $outputDirectory = Join-Path $TestDrive "rendered-$destination"
            $combined = Join-Path $TestDrive "combined-$destination.md"
            $audit = Join-Path $TestDrive "audit-$destination.md"
            $result = Invoke-NativeWorkflow -Arguments @(
                'prepare-markdown', '--path', $artifact,
                '--destination', $destination, '--output-directory', $outputDirectory,
                '--combined-path', $combined, '--audit-document-path', $audit
            )
            $result.ExitCode | Should -Be 0 -Because $result.Errors
            $receipt = $result.Output | ConvertFrom-Json -AsHashtable
            $receipt.findings.Count | Should -Be $scenarios.Count

            foreach ($scenario in $scenarios) {
                $expected = if ($scenario.Field.Label) {
                    "**$($scenario.Field.Label)**:`n`n$($scenario.Form.Content)"
                } else {
                    $scenario.Form.Content
                }
                $paths = @(
                    (Join-Path $outputDirectory "$($scenario.Finding.id).md")
                    $combined
                    $audit
                )
                foreach ($path in $paths) {
                    $reason =
                        "$destination/$($scenario.Form.Name)/$($scenario.Field.Name) retains " +
                        "authored structure in $path"
                    $text = [IO.File]::ReadAllText($path)
                    $text.Contains($expected, [StringComparison]::Ordinal) |
                        Should -BeTrue -Because $reason
                    (ConvertFrom-Markdown -InputObject $text).Html |
                        Should -Match $scenario.Form.Html -Because $reason
                }
            }
        }
    }

    # Exercise the documented file input rather than a serializer-generated substitute, so JSON
    # escapes and the exact prose survive the real add, update, and document-rendering commands.
    It 'validates a generated adjudicator assignment with artifact paths' {
        $state = Join-Path $TestDrive 'adjudicator schema'
        $reviewers = Join-Path $state 'findings'
        $null = New-Item -ItemType Directory -Path $state, $reviewers -Force
        $preparedSource = Invoke-NativeWorkflow -Arguments @(
            'prepare-source', '--session-state', $state, '--kind', 'directorySnapshot',
            '--source-root', $state
        )
        $preparedSource.ExitCode | Should -Be 0 -Because $preparedSource.Errors
        $scope = Join-Path $state 'scope.md'
        [IO.File]::WriteAllText($scope, '# Scope', [Text.UTF8Encoding]::new($false))
        $candidates = Write-JsonFile -Path (Join-Path $state 'merge-candidates.json') -Value @{
            schemaVersion = 1
            clusters = @(@{ findingIds = @('F-1', 'F-2') })
        }
        $reviewerPath = Write-JsonFile -Path (Join-Path $reviewers 'reviewer.json') -Value @{
            schemaVersion = 4
            kind = 'reviewer'
            reviewerId = 'reviewer-1'
            focusArea = 'focus.md'
            findings = @(
                @{
                    schemaVersion = 1
                    id = 'F-1'
                    sourceFindingIds = @('F-1')
                    origin = 'reviewer'
                    title = 'Finding F-1'
                    description = 'Description'
                    reasoning = 'Reasoning'
                    consequence = 'Consequence'
                    recommendedAction = 'Fix'
                    anchor = @{ kind = 'file'; path = 'src/F-1.rs' }
                },
                @{
                    schemaVersion = 1
                    id = 'F-2'
                    sourceFindingIds = @('F-2')
                    origin = 'reviewer'
                    title = 'Finding F-2'
                    description = 'Description'
                    reasoning = 'Reasoning'
                    consequence = 'Consequence'
                    recommendedAction = 'Fix'
                    anchor = @{ kind = 'file'; path = 'src/F-2.rs' }
                }
            )
            removed = @()
        }
        $index = Invoke-NativeWorkflow -Arguments @(
            'finding-index', '--reviewer-directory', $reviewers,
            '--output-path', (Join-Path $state 'finding-index.json')
        )
        $index.ExitCode | Should -Be 0 -Because $index.Errors
        $assignmentBatch = Invoke-NativeWorkflow -Arguments @(
            'prepare-adjudicator-assignments', '--candidates-path', $candidates,
            '--reviewer-directory', $reviewers, '--session-state', $state,
            '--scope-path', $scope, '--output-directory', (Join-Path $state 'attempts'),
            '--skill-root', $script:SkillRoot
        )
        $assignmentBatch.ExitCode | Should -Be 0 -Because $assignmentBatch.Errors
        $assignment = ($assignmentBatch.Output | ConvertFrom-Json).prepared[0].assignmentPath
        Assert-RuntimeWorkflowRecord -Path $assignment -Definition 'workerAssignment'
        $record = Get-Content -LiteralPath $assignment -Raw | ConvertFrom-Json
        $record.findingArtifactPaths.'F-1' | Should -Be $reviewerPath
    }

    It 'preserves multiline markdown findings through file-based commands' {
        $state = Join-Path $TestDrive "multiline finding O'Brien"
        $finding = [ordered]@{
            title = 'Preserve multiline Markdown'
            description = "First paragraph.`n`nSecond paragraph."
            reasoning = "Reproduce the issue in this order:`n`n1. First step`n2. Second step"
            consequence = "Affected cases:`n`n- First case`n- Second case"
            recommendedAction = @(
                'Use the following output:'
                ''
                '```text'
                'First line'
                'Second line'
                '```'
            ) -join "`n"
            references = @()
            impactedLocations = @()
            anchor = [ordered]@{
                kind = 'line'
                path = 'src/retry.rs'
                startLine = 42
                endLine = 42
                side = 'right'
            }
        }
        $renderedPaths = Invoke-FindingMarkdownRoundTrip `
            -StateDirectory $state -Finding $finding
        foreach ($path in $renderedPaths) {
            $text = [IO.File]::ReadAllText($path)
            $html = (ConvertFrom-Markdown -InputObject $text).Html
            $html | Should -Match '<ol>'
            $html | Should -Match '<ul>'
            $html | Should -Match '<pre><code class="language-text">'
        }
    }

    It 'preserves the documented finding example through file-based commands' {
        $state = Join-Path $TestDrive "documented finding O'Brien"
        $reviewPath = Join-Path $script:SkillRoot 'finding-writeup.md'
        $examples = [regex]::Matches(
            [IO.File]::ReadAllText($reviewPath),
            '(?ms)^```json\r?\n(?<json>.*?)^```'
        )
        $json = @(
            $examples | ForEach-Object {
                $candidate = $_.Groups['json'].Value |
                    ConvertFrom-Json -AsHashtable
                if ($candidate.ContainsKey('finding')) {
                    $_.Groups['json'].Value
                }
            }
        )
        $json.Count | Should -Be 1
        $finding = ($json[0] | ConvertFrom-Json -AsHashtable).finding
        $null = Invoke-FindingMarkdownRoundTrip `
            -StateDirectory $state -Finding $finding
    }

    It 'executes the checked-in self-review rendering recipe under strict PowerShell' -ForEach @(
        @{ Empty = $false }
        @{ Empty = $true }
    ) {
        $state = Join-Path $TestDrive "self review $Empty O'Brien"
        $null = New-Item -ItemType Directory -Path $state -Force
        if ($Empty) {
            $findings = @()
        } else {
            $findings = @(
                (New-Finding -Id 'F1' -Prose 'First finding')
                (New-Finding -Id 'F2' -Prose 'Second finding')
            )
            $findings[1].origin = 'synthesis'
        }
        Write-JsonFile -Path (Join-Path $state 'findings.json') -Value @{
            schemaVersion = 1
            kind = 'consolidated'
            findings = $findings
        } | Out-Null
        if (-not $Empty) {
            Write-JsonFile -Path (Join-Path $state 'audit-decisions.json') -Value @{
                schemaVersion = 1
                decisions = @(
                    @{ findingId = 'F1'; decision = 'auto-approved'; recordedUtc = '2024-05-06T09:10:11Z' }
                    @{ findingId = 'F2'; decision = 'needs-audit'; recordedUtc = '2024-05-06T09:10:11Z' }
                )
            } | Out-Null
            $policyJournal = Join-Path $state 'audit-decisions.json'
            $policyJournalBefore = [Convert]::ToBase64String(
                [IO.File]::ReadAllBytes($policyJournal)
            )
        }

        $recipe = [IO.File]::ReadAllText(
            (Join-Path $script:SkillRoot 'pwsh-calls\render-self-review.md')
        )
        $command = [regex]::Match($recipe, '(?s)```text\s*(.*?)```').Groups[1].Value
        $command | Should -Not -BeNullOrEmpty
        $command = $command.Replace('{{SKILL_ROOT}}', $script:SkillRoot)
        $command = $command.Replace('{{SESSION_STATE}}', $state)
        $initialization = @'
#Requires -Version 7.6
Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $true
'@
        $execution = Invoke-Executable -Executable $script:PowerShellPath -Arguments @(
            '-NoProfile', '-NonInteractive', '-Command', ($initialization + "`n" + $command)
        )
        $execution.ExitCode | Should -Be 0 -Because $execution.Errors
        $result = $execution.Output | ConvertFrom-Json -AsHashtable
        $result.destination | Should -BeExactly 'tracker'
        $result.combinedPath | Should -BeExactly (Join-Path $state 'self-review-findings.md')
        Test-Path -LiteralPath $result.combinedPath -PathType Leaf | Should -BeTrue
        $result.findings.Count | Should -Be $(if ($Empty) { 0 } else { 2 })

        foreach ($finding in $result.findings) {
            [IO.Path]::IsPathFullyQualified($finding.path) | Should -BeTrue
            $text = [IO.File]::ReadAllText($finding.path)
            if ($finding.findingId -eq 'F2') {
                $text | Should -Match ([regex]::Escape(
                    'Note: this is a low-confidence finding. Consider carefully before accepting the recommendation.'
                ))
            } else {
                $text | Should -Not -Match 'this is a low-confidence finding'
            }
            ([IO.File]::ReadAllText($result.combinedPath)) |
                Should -Match ([regex]::Escape($text.Trim()))
        }
        if ($Empty) {
            Test-Path -LiteralPath (Join-Path $state 'audit-decisions.json') -PathType Leaf |
                Should -BeFalse
        } else {
            [Convert]::ToBase64String(
                [IO.File]::ReadAllBytes($policyJournal)
            ) | Should -BeExactly $policyJournalBefore
        }
    }

    It 'executes the checked-in query recipe quoting and continuation in <Shell>' -ForEach @(
        @{ Shell = 'powershell' }
        @{ Shell = 'bash' }
    ) {
        if ($Shell -eq 'bash' -and -not $script:BashPath) {
            Set-ItResult -Skipped -Because 'Bash is unavailable'
            return
        }

        $directory = Join-Path $TestDrive "$Shell O'Brien `$literal ``tick 雪"
        $null = New-Item -ItemType Directory -Path $directory -Force
        $capture = Join-Path $directory "capture O'Brien.json"
        $request = Join-Path $directory "request O'Brien.json"
        $diagnostics = Join-Path $directory "diagnostics O'Brien.json"
        $firstFile = "src\space O'Brien `$literal ``tick `"雪`".rs"
        $secondFile = "src/other O'Brien 雪.rs"
        $document = [IO.File]::ReadAllText($script:QueryFixture) | ConvertFrom-Json -AsHashtable
        $template = $document.threads[0] | ConvertTo-Json -Depth 100 -Compress
        $document.threads = @(
            foreach ($index in 1..21) {
                $thread = $template | ConvertFrom-Json -AsHashtable
                $thread.id = "thread-$index"
                $thread.context.filePath = if ($index % 2) {
                    $firstFile.Replace('\', '/')
                } else {
                    $secondFile
                }
                $thread
            }
        )
        [IO.File]::WriteAllText(
            $capture,
            ($document | ConvertTo-Json -Depth 100),
            [Text.UTF8Encoding]::new($false)
        )
        $before = [IO.File]::ReadAllBytes($capture)
        $values = @{
            CONTEXT_PATH = $capture
            REQUEST_PATH = $request
            INPUT_DIAGNOSTICS_PATH = $diagnostics
            FIRST_FILE = $firstFile
            SECOND_FILE = $secondFile
        }
        $pattern = '(?s)```{0}\r?\n(?<body>.*?)\r?\n```' -f $Shell
        $blocks = @([regex]::Matches($script:QueryRecipe, $pattern))
        $blocks.Count | Should -Be 1
        $program = Expand-QueryRecipe -Program $blocks[0].Groups['body'].Value `
            -Shell $Shell -Values $values
        $created = Invoke-QueryRecipe -Shell $Shell -Program $program -Directory $directory
        $created.ExitCode | Should -Be 0 -Because $created.Errors
        $lines = @($created.Output -split '\r?\n' | Where-Object { $_ })
        $lines.Count | Should -Be 2
        (ConvertFrom-Json -InputObject $lines[0]).requestPath | Should -BeExactly $request
        $saved = [IO.File]::ReadAllText($request) | ConvertFrom-Json -AsHashtable
        $saved.options.files | Should -Be @($firstFile.Replace('\', '/'), $secondFile)

        $stageTwo = [regex]::Match(
            $script:QueryRecipe,
            '(?s)# Stage 2: read and continue.*?```text\r?\n(?<body>.*?)\r?\n```'
        )
        $nextLines = @($stageTwo.Groups['body'].Value -split '\r?\n' |
            Where-Object { $_ -match ' --next$' })
        $nextLines.Count | Should -Be 1
        $nextCommand = $nextLines[0].Replace('"{{REQUEST_PATH}}"', "'{{REQUEST_PATH}}'")
        $continuation = Expand-QueryRecipe -Program $nextCommand -Shell $Shell -Values $values
        if ($Shell -eq 'powershell') {
            $continuation = @'
#Requires -Version 7.6
Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $true
'@ + "`n" + $continuation
        } else {
            $continuation = "set -e`n" + $continuation
        }

        [IO.File]::WriteAllText(
            $capture,
            '{"private":"raw capture sentinel"}',
            [Text.UTF8Encoding]::new($false)
        )
        $refused = Invoke-QueryRecipe -Shell $Shell -Program $continuation -Directory $directory
        $refused.ExitCode | Should -Not -Be 0
        $refused.Output | Should -BeNullOrEmpty
        $refused.Errors | Should -Not -Match 'raw capture sentinel'
        [IO.File]::WriteAllBytes($capture, $before)

        $ids = [Collections.Generic.HashSet[string]]::new([StringComparer]::Ordinal)
        $page = ConvertFrom-Json -InputObject $lines[1]
        $page.complete | Should -BeFalse
        $page.nextCursor | Should -Not -BeNullOrEmpty
        for ($attempt = 0; $attempt -lt 25; $attempt++) {
            foreach ($item in $page.items) {
                $ids.Add($item.threadId) | Should -BeTrue
            }
            if ($page.complete) { break }
            $continued = Invoke-QueryRecipe -Shell $Shell -Program $continuation -Directory $directory
            $continued.ExitCode | Should -Be 0 -Because $continued.Errors
            $page = ConvertFrom-Json -InputObject $continued.Output
        }
        $page.complete | Should -BeTrue
        $ids.Count | Should -Be 21
        [Convert]::ToBase64String([IO.File]::ReadAllBytes($capture)) |
            Should -BeExactly ([Convert]::ToBase64String($before))

        $values.CONTEXT_PATH = Join-Path $directory 'missing capture.json'
        $values.REQUEST_PATH = Join-Path $directory 'failed request.json'
        $values.INPUT_DIAGNOSTICS_PATH = Join-Path $directory 'failed diagnostics.json'
        $failed = Invoke-QueryRecipe -Shell $Shell -Program (
            Expand-QueryRecipe -Program $blocks[0].Groups['body'].Value `
                -Shell $Shell -Values $values
        ) -Directory $directory
        $failed.ExitCode | Should -Not -Be 0
        $failed.Output | Should -BeNullOrEmpty
        $failed.Errors | Should -Not -BeNullOrEmpty
        [IO.File]::Exists($values.REQUEST_PATH) | Should -BeFalse

        $values.CONTEXT_PATH = $capture
        $invalidQuery = (Expand-QueryRecipe -Program $blocks[0].Groups['body'].Value `
            -Shell $Shell -Values $values).Replace(
                '--query threads',
                '--query not-a-query'
            )
        $failedQuery = Invoke-QueryRecipe -Shell $Shell -Program $invalidQuery `
            -Directory $directory
        $failedQuery.ExitCode | Should -Not -Be 0
        $failedQuery.Output | Should -BeNullOrEmpty
        $failedQuery.Errors | Should -Not -BeNullOrEmpty
        [IO.File]::Exists($values.REQUEST_PATH) | Should -BeFalse
    }
}
