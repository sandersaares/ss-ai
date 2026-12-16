#Requires -Version 7.6

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $true

BeforeAll {
    $script:PowerShellPath = (Get-Process -Id $PID).Path
    $script:SkillRoot = [IO.Path]::GetFullPath(
        (Join-Path $PSScriptRoot '..\skills\ss-review')
    )
    $script:NativePath = (
        Get-Command ss-ai -CommandType Application -ErrorAction Stop |
            Select-Object -First 1
    ).Source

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

    function Invoke-RenderRequest {
        [CmdletBinding(PositionalBinding = $false)]
        param(
            [Parameter(Mandatory)]
            [System.Collections.IDictionary] $Request
        )

        $path = Join-Path $TestDrive ("render-request-$([guid]::NewGuid().ToString('N')).json")
        Write-JsonFile -Path $path -Value $Request | Out-Null
        try {
            $result = Invoke-NativeWorkflow -Arguments @('render', '--request-path', $path)
            $result.ExitCode | Should -Be 0 -Because $result.Errors
            $result.Output | ConvertFrom-Json -AsHashtable
        } finally {
            Remove-Item -LiteralPath $path -Force
        }
    }
}

Describe 'PowerShell and native runtime interoperation' {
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
        $line = @($dispatch.dispatchPrompt -split "`n" |
            Where-Object { $_ -like "PowerShell: *workflow worker-document --assignment-path *" } |
            Select-Object -First 1)
        $line.Count | Should -Be 1
        $reader = $line[0].Substring('PowerShell: '.Length)
        $reader | Should -Match "O''Brien"

        $initialization = @'
#Requires -Version 7.6
Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $true
'@
        $success = Invoke-Executable -Executable $script:PowerShellPath -Arguments @(
            '-NoProfile', '-NonInteractive', '-Command', ($initialization + "`n" + $reader)
        )
        $success.ExitCode | Should -Be 0 -Because $success.Errors
        ($success.Output | ConvertFrom-Json -AsHashtable).documents.Count |
            Should -BeGreaterThan 0

        $quotedAssignment = "'$($dispatch.assignmentPath.Replace("'", "''"))'"
        $missingAssignment = "'$((Join-Path $state 'missing O''Brien assignment.json').Replace("'", "''"))'"
        $reader = $reader.Replace($quotedAssignment, $missingAssignment)
        $command = @(
            $initialization
            $reader
            'if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }'
            "Write-Output 'DEPENDENT COMMAND RAN'"
        ) -join "`n"
        $failure = Invoke-Executable -Executable $script:PowerShellPath -Arguments @(
            '-NoProfile', '-NonInteractive', '-Command', $command
        )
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

        foreach ($form in $forms) {
            foreach ($field in $fields) {
                $finding = New-Finding -Id 'F1' -Prose 'ordinary'
                $finding[$field.Name] = $form.Content
                foreach ($destination in @('pullRequest', 'tracker')) {
                    $rendered = Invoke-RenderRequest -Request @{
                        operation = 'findingRender'
                        finding = $finding
                        destination = $destination
                    }
                    $expected = if ($field.Label) {
                        "**$($field.Label)**:`n`n$($form.Content)"
                    } else {
                        $form.Content
                    }
                    $rendered.blocks | Should -Contain $expected `
                        -Because "$($form.Name)/$($field.Name)/$destination preserves authored blocks"
                    $html = ConvertFrom-Markdown -InputObject ($rendered.blocks -join "`n`n")
                    $html.Html | Should -Match $form.Html `
                        -Because "$($form.Name)/$($field.Name)/$destination retains HTML structure"
                }
            }
        }

        $findings = @(
            for ($index = 0; $index -lt $forms.Count; $index++) {
                New-Finding -Id "F$($index + 1)" -Prose $forms[$index].Content
            }
        )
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
            $receipt.findings.Count | Should -Be $forms.Count

            foreach ($formIndex in 0..($forms.Count - 1)) {
                $form = $forms[$formIndex]
                $paths = @(
                    (Join-Path $outputDirectory "F$($formIndex + 1).md")
                    $combined
                    $audit
                )
                foreach ($path in $paths) {
                    $text = [IO.File]::ReadAllText($path)
                    (ConvertFrom-Markdown -InputObject $text).Html |
                        Should -Match $form.Html `
                        -Because "$destination/$($form.Name) retains structure in $path"
                }
            }
        }
    }

    # Exercise the documented file input rather than a serializer-generated substitute, so JSON
    # escapes and the exact prose survive the real add, update, and document-rendering commands.
    It 'preserves the documented multiline finding through file-based commands' {
        $state = Join-Path $TestDrive "documented finding O'Brien"
        $null = New-Item -ItemType Directory -Path $state -Force
        $artifact = Write-JsonFile -Path (Join-Path $state 'findings.json') -Value @{
            schemaVersion = 1
            kind = 'consolidated'
            findings = @(
                (New-Finding -Id 'F1' -Prose 'Existing finding')
                (New-Finding -Id 'F2' -Prose 'Unaffected finding')
            )
        }
        $reviewPath = Join-Path $script:SkillRoot 'review.md'
        $examples = [regex]::Matches(
            [IO.File]::ReadAllText($reviewPath),
            '(?ms)^```json\r?\n(?<json>.*?)^```'
        )
        $examples.Count | Should -Be 1
        $json = $examples[0].Groups['json'].Value
        $finding = $json | ConvertFrom-Json -AsHashtable
        $findingPath = Join-Path $state 'finding input.json'
        [IO.File]::WriteAllText($findingPath, $json, [Text.UTF8Encoding]::new($false))

        $added = Invoke-NativeWorkflow -Arguments @(
            'add-finding', '--artifact-path', $artifact,
            '--finding-path', $findingPath, '--origin', 'synthesis',
            '--source-id', 'g1-1'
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
                $finding[$field].Contains("`n") | Should -BeTrue `
                    -Because "$field demonstrates multiline input"
                $record[$field] | Should -BeExactly $finding[$field]
            }
        }

        $outputDirectory = Join-Path $state 'rendered'
        $combined = Join-Path $state 'combined.md'
        $audit = Join-Path $state 'audit.md'
        $rendered = Invoke-NativeWorkflow -Arguments @(
            'prepare-markdown', '--path', $artifact,
            '--output-directory', $outputDirectory,
            '--destination', 'tracker',
            '--combined-path', $combined, '--audit-document-path', $audit
        )
        $rendered.ExitCode | Should -Be 0 -Because $rendered.Errors

        foreach ($path in @($combined, $audit, (Join-Path $outputDirectory "$addedId.md"))) {
            $text = [IO.File]::ReadAllText($path)
            foreach ($field in @('description', 'reasoning', 'consequence', 'recommendedAction')) {
                $text.Contains($finding[$field], [StringComparison]::Ordinal) |
                    Should -BeTrue -Because "$path preserves $field"
            }
            $html = (ConvertFrom-Markdown -InputObject $text).Html
            $html | Should -Match '<ol>'
            $html | Should -Match '<ul>'
            $html | Should -Match '<pre><code class="language-text">'
        }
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
}
