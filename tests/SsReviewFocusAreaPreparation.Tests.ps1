#Requires -Version 7.6

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $true

BeforeAll {
    $script:Skill = Join-Path (Split-Path -Parent $PSScriptRoot) 'skills\ss-review'
    # Fixture spans use real line positions so validation and copying exercise the same contract.
    function New-TestSpan {
        param([string] $Path, [int] $Start, [int] $End, [string] $Root = 'instruction-set-raw')
        [ordered]@{ root = $Root; path = $Path; startLine = $Start; endLine = $End }
    }

    # Provides complete explicit defaults, including the empty arrays implicated in the report.
    function New-TestApplicability {
        [ordered]@{
            effectiveScope = 'No explicit restriction; interpret the guideline in context.'
            declarations = @()
            origins = @()
            uncertainties = @()
        }
    }

    # Keeps test chapters independent while assigning original-source attribution mechanically.
    function New-TestChapter {
        param([string] $Id, [string] $Category, [string] $Path, [int] $Start, [int] $End)
        [ordered]@{
            id = $Id
            categoryId = $Category
            content = New-TestSpan $Path $Start $End
            sources = @((New-TestSpan $Path $Start $End 'instruction-set-source'))
            applicability = @((New-TestApplicability))
        }
    }

    # Serializes the mutable fixture as the input file consumed by the CLI.
    function Save-TestFocusMap {
        [IO.File]::WriteAllText($script:MapPath, (ConvertTo-Json -InputObject $script:Map -Depth 100 -Compress), [Text.UTF8Encoding]::new($false))
    }

    function Receive-FocusPreparationCommand {
        param([Diagnostics.Process] $Process)
        try {
            $stdout = $Process.StandardOutput.ReadToEndAsync()
            $stderr = $Process.StandardError.ReadToEndAsync()
            $Process.WaitForExit()
            [pscustomobject]@{
                ExitCode = $Process.ExitCode
                Output = $stdout.GetAwaiter().GetResult()
                Error = $stderr.GetAwaiter().GetResult()
            }
        } finally { $Process.Dispose() }
    }

    # Runs focus-area commands through the native process and JSON boundary.
    function Invoke-TestFocusNative {
        param([string[]] $Arguments)
        $native = (Get-Command ss-ai -CommandType Application -ErrorAction Stop | Select-Object -First 1).Source
        $start = [Diagnostics.ProcessStartInfo]::new($native)
        $start.UseShellExecute = $false
        $start.RedirectStandardOutput = $true
        $start.RedirectStandardError = $true
        $start.StandardOutputEncoding = [Text.UTF8Encoding]::new($false, $true)
        $start.StandardErrorEncoding = [Text.UTF8Encoding]::new($false, $true)
        foreach ($argument in @('workflow') + $Arguments) { $start.ArgumentList.Add($argument) }
        Receive-FocusPreparationCommand ([Diagnostics.Process]::Start($start))
    }

    # The executable owns validation and rendering; inspect its published files rather than internals.
    function Invoke-TestFocusMap {
        param([string] $Path = $script:MapPath, [switch] $Complete)
        $name = if ($Complete) { 'assemble-focus-areas' } else { 'validate-focus-area-map' }
        $result = Invoke-TestFocusNative @($name, '--session-state', $script:Session, '--map-path', $Path)
        if ($result.ExitCode -ne 0) { throw $result.Error }
        $result.Output | ConvertFrom-Json
    }

    # Returns the digest over the exact bytes supplied to the native assembler.
    function Get-TestFocusMapSha256 {
        $hash = [Security.Cryptography.SHA256]::HashData([IO.File]::ReadAllBytes($script:MapPath))
        [Convert]::ToHexString($hash).ToLowerInvariant()
    }

    function Get-TestFocusDocuments {
        $null = Invoke-TestFocusMap -Complete
        $documents = @{}
        foreach ($category in $script:Map.categories) {
            $path = "focus-areas\focus-$($category.id).md"
            $documents[$path] = [IO.File]::ReadAllText((Join-Path $script:Session $path))
        }
        $documents['instruction-set-categories.md'] = [IO.File]::ReadAllText((Join-Path $script:Session 'instruction-set-categories.md'))
        $documents
    }

    function Invoke-TestExpansion {
        param([string] $Operation, $InputRecord, [string] $ReferenceId)
        $arguments = @('update-focus-area-expansion', '--session-state', $script:Session, '--operation', $Operation.ToLowerInvariant())
        if ($null -ne $InputRecord) {
            $inputPath = Join-Path $script:Session 'expansion-input.json'
            [IO.File]::WriteAllText($inputPath, (ConvertTo-Json -InputObject $InputRecord -Depth 100 -Compress), [Text.UTF8Encoding]::new($false))
            $arguments += @('--input-path', $inputPath)
        }
        if ($ReferenceId) { $arguments += @('--reference-id', $ReferenceId) }
        $result = Invoke-TestFocusNative $arguments
        if ($result.ExitCode -ne 0) { throw $result.Error }
        $result.Output | ConvertFrom-Json
    }

    # Records the verifier's current-digest observations through the production command.
    function Record-TestScopeVerification {
        param(
            [string] $Stage = $script:Session,
            [string] $MapPath = $script:MapPath,
            [Parameter(Mandatory)]
            [string] $GenerationId
        )

        $chapters = @()
        $after = $null
        do {
            $arguments = @(
                'inspect-focus-area-map', '--session-state', $Stage, '--map-path', $MapPath,
                '--mode', 'chapters', '--limit', '50'
            )
            if ($after) { $arguments += @('--after', $after) }
            $inspection = Invoke-TestFocusNative $arguments
            if ($inspection.ExitCode -ne 0) { throw $inspection.Error }
            $page = $inspection.Output | ConvertFrom-Json
            $chapters += @($page.chapters | ForEach-Object {
                @{
                    chapterId = $_.id
                    observedDigest = $_.chapterDigest
                    verdict = 'verified'
                    note = 'Verified retained scope and provenance.'
                }
            })
            $after = $page.nextAfter
        } while (-not $page.complete)

        $comparison = Invoke-TestFocusNative @(
            'inspect-focus-area-map', '--session-state', $Stage, '--map-path', $MapPath,
            '--mode', 'compare', '--limit', '50'
        )
        if ($comparison.ExitCode -ne 0) { throw $comparison.Error }
        $comparison = $comparison.Output | ConvertFrom-Json
        $inputPath = Join-Path $Stage 'scope-verification-input.json'
        @{
            chapters = $chapters
            verdict = 'clean'
            mapSha256 = $comparison.mapSha256
            outputsSha256 = $comparison.outputsSha256
            omissions = @()
            summary = 'Generated scope and provenance match the retained sources.'
            emptyMapConfirmed = ($chapters.Count -eq 0)
        } | ConvertTo-Json -Depth 20 |
            Set-Content -LiteralPath $inputPath
        $record = Invoke-TestFocusNative @(
            'update-focus-area-verification', '--session-state', $Stage,
            '--map-path', $MapPath, '--operation', 'record',
            '--generation-id', $GenerationId, '--input-path', $inputPath
        )
        if ($record.ExitCode -ne 0) { throw $record.Error }
        $record.Output | ConvertFrom-Json
    }
}

Describe 'ss-review focus-area preparation' {
    BeforeEach {
        $script:AlternatePaths = $false
        $script:Session = Join-Path $TestDrive ([guid]::NewGuid().ToString('N'))
        $script:MapPath = Join-Path $script:Session 'focus-area-map.json'
        $script:ScopedText = @(
            '---'
            'applyTo: "**/*.ps1,**/*.psm1"'
            '---'
            'Scope: this file applies only to agent workflows.'
            ''
            '# Named arguments'
            ''
            'Require named arguments.'
            ''
            '## Fuzzing exception'
            ''
            'Permit bounded fuzzing.'
            ''
            '## Fuzzing exception'
            ''
            'Retain sibling exception context.'
        ) -join "`n"
        foreach ($root in @('instruction-set-source', 'instruction-set-raw')) {
            $directory = Join-Path $script:Session $root
            New-Item -ItemType Directory -Path $directory -Force | Out-Null
            # Equivalent declarations arrive with different line endings in the reported failure.
            $text = if ($root -eq 'instruction-set-raw') { $script:ScopedText.Replace("`n", "`r`n") } else { $script:ScopedText }
            [IO.File]::WriteAllText((Join-Path $directory 'scoped.md'), $text)
            [IO.File]::WriteAllText((Join-Path $directory 'general.md'), "# General`n`nKeep names clear.`n")
        }
        $script:Map = [ordered]@{
            schemaVersion = 1
            categories = @(
                [ordered]@{ id = 'scripts'; title = 'Script contracts' }
                [ordered]@{ id = 'general'; title = 'General guidance' }
            )
            chapters = @(
                (New-TestChapter 'named-arguments' 'scripts' 'scoped.md' 6 8)
                (New-TestChapter 'fuzzing' 'scripts' 'scoped.md' 10 12)
                (New-TestChapter 'sibling' 'scripts' 'scoped.md' 14 16)
                (New-TestChapter 'general' 'general' 'general.md' 1 3)
            )
        }
        foreach ($chapter in $script:Map.chapters[0..2]) {
            $chapter.applicability[0].effectiveScope = 'Agent workflows matching either **/*.ps1 or **/*.psm1.'
            $chapter.applicability[0].declarations = @((New-TestSpan 'scoped.md' 1 4))
        }
        Save-TestFocusMap
        [IO.File]::WriteAllText((Join-Path $script:Session 'focus-area-expansion-status.json'), '{"schemaVersion":2,"state":"Complete","references":[]}')
    }

    It 'allows a shared file owner while <CommandName> reads' -ForEach @(
        @{ CommandName = 'validate-focus-area-map' }
        @{ CommandName = 'update-focus-area-map' }
        @{ CommandName = 'assemble-focus-areas' }
        @{ CommandName = 'update-focus-area-expansion' }
    ) {
        # A separate process owns the shared descriptor so readers cannot inherit it.
        $holderPath = Join-Path $script:Session 'publisher.ps1'
        [IO.File]::WriteAllText($holderPath, @'
#Requires -Version 7.6
param([string] $Session)
Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $true
$lock = [IO.File]::Open((Join-Path $Session 'focus-area-cache-operation.lock'),
    [IO.FileMode]::OpenOrCreate, [IO.FileAccess]::Read, [IO.FileShare]::Read)
try {
    [Console]::Out.WriteLine('ready')
    [Console]::Out.Flush()
    $null = [Console]::In.ReadLine()
} finally {
    $lock.Dispose()
}
'@)
        $start = [Diagnostics.ProcessStartInfo]::new((Get-Process -Id $PID).Path)
        $start.UseShellExecute = $false
        $start.RedirectStandardInput = $true
        $start.RedirectStandardOutput = $true
        $start.RedirectStandardError = $true
        foreach ($arg in @('-NoProfile', '-NonInteractive', '-File', $holderPath, '-Session', $script:Session)) {
            $start.ArgumentList.Add($arg)
        }
        $holder = [Diagnostics.Process]::Start($start)
        $arguments = @($CommandName, '--session-state', $script:Session)
        switch ($CommandName) {
            'update-focus-area-expansion' { $arguments += @('--operation', 'read') }
            'update-focus-area-map' {
                $arguments += @('--path', (Join-Path $script:Session 'merged-map.json'), '--operation', 'append', '--input-path', $script:MapPath)
            }
            default { $arguments += @('--map-path', $script:MapPath) }
        }
        try {
            $holder.StandardOutput.ReadLine() | Should -BeExactly 'ready'
            {
                $probe = [IO.File]::Open((Join-Path $script:Session 'focus-area-cache-operation.lock'), 'Open', 'ReadWrite', 'None')
                $probe.Dispose()
            } | Should -Throw
            $result = Invoke-TestFocusNative $arguments
            $result.ExitCode | Should -Be 0 -Because $result.Error
            $holder.StandardInput.WriteLine('release')
            $holder.StandardInput.Flush()
            $holder.WaitForExit()
            $holder.ExitCode | Should -Be 0 -Because $holder.StandardError.ReadToEnd()
        } finally {
            if (-not $holder.HasExited) {
                $holder.StandardInput.Close()
                $holder.WaitForExit()
            }
            $holder.Dispose()
        }
    }

    It 'renders exact headings, source lines, frontmatter and independent scopes with LF endings' {
        $documents = Get-TestFocusDocuments
        $scripts = $documents['focus-areas\focus-scripts.md']
        $scripts | Should -Match '(?m)^# Named arguments$'
        ([regex]::Matches($scripts, '(?m)^## Fuzzing exception$')).Count | Should -Be 4 # Content and quoted source headings.
        $scripts | Should -Match 'Require named arguments\.'
        $scripts | Should -Match 'Retain sibling exception context\.'
        $scripts | Should -Match ([regex]::Escape(($script:ScopedText -split "`n")[0..3] -join "`n"))
        $scripts | Should -Match 'Source: instruction-set-source\\scoped\.md:10-12'
        $scripts | Should -Not -Match "`r"
        $documents['focus-areas\focus-general.md'] | Should -Match 'Effective scope: No explicit restriction; interpret the guideline in context\.'
        $documents['focus-areas\focus-general.md'] | Should -Not -Match 'agent workflows'
        $documents['instruction-set-categories.md'] | Should -Match 'Content: instruction-set-raw\\scoped\.md:14-16'
    }

    It 'keeps reference alternatives, original exception context and uncertainty evidence explicit' {
        $context = $script:Map.chapters[0].applicability[0]
        $context.declarations += New-TestSpan 'scoped.md' 14 16 'instruction-set-source'
        $context.origins = @('https://example.invalid/referrer', 'https://example.invalid/guidance')
        $alternative = New-TestApplicability
        $alternative.effectiveScope = 'Published scripts; applicability outside publication is uncertain.'
        $alternative.declarations = @((New-TestSpan 'general.md' 1 3 'instruction-set-source'))
        $alternative.origins = @('instruction-set-source\general.md', 'https://example.invalid/guidance')
        $alternative.uncertainties = @([ordered]@{
            reason = 'The referring contexts differ.'
            evidence = @((New-TestSpan 'scoped.md' 4 4 'instruction-set-source'))
        })
        $script:Map.chapters[0].applicability += $alternative
        Save-TestFocusMap
        $metadata = (Get-TestFocusDocuments)['focus-areas\focus-scripts.md']
        $metadata | Should -Match 'Applicability alternative 2:'
        $metadata | Should -Match 'Scope uncertainty: The referring contexts differ\.'
        $metadata | Should -Match 'Scope: this file applies only to agent workflows\.'
        $metadata | Should -Match 'Retain sibling exception context\.'
        $metadata | Should -Match "https://example.invalid/referrer`nhttps://example.invalid/guidance"
        $metadata | Should -Match 'Source: instruction-set-source\\scoped.md:6-8'
    }

    It 'retains mixed scopes, leading source whitespace, and Unicode without newline-dependent comparisons' {
        $script:Map.chapters[3].categoryId = 'scripts'
        $script:Map.categories = @($script:Map.categories[0])
        $script:Map.chapters[0].sources[0].startLine = 5
        # Generate non-ASCII input without tying the test file's encoding to the fixture's encoding.
        $text = "# General`r`n`r`nName: $([char] 0x00E4)."
        foreach ($root in @('instruction-set-source', 'instruction-set-raw')) {
            [IO.File]::WriteAllText((Join-Path $script:Session "$root\general.md"), $text)
        }
        $script:Map.chapters[0].applicability[0].effectiveScope += "`r`nRetain the declared alternatives."
        Save-TestFocusMap
        $documents = Get-TestFocusDocuments
        $output = $documents['focus-areas\focus-scripts.md']
        $output | Should -Match ([regex]::Escape("Name: $([char] 0x00E4)."))
        $output | Should -Match 'Effective scope: Agent workflows matching either'
        $output | Should -Match 'Effective scope: No explicit restriction; interpret the guideline in context\.'
        $output | Should -Not -Match "`r"
    }

    It 'rejects schema drift before rendering: <Case>' -ForEach @(
        @{ Case = 'missing uncertainty'; Change = { $script:Map.chapters[0].applicability[0].Remove('uncertainties') } }
        @{ Case = 'null uncertainty'; Change = { $script:Map.chapters[0].applicability[0].uncertainties = $null } }
        @{ Case = 'range alias'; Change = { $script:Map.chapters[0].content['sourceLineRange'] = @(6, 8) } }
        @{ Case = 'copied text alias'; Change = { $script:Map.chapters[0].applicability[0]['declarationContextVerbatim'] = 'Scope' } }
        @{ Case = 'unknown version'; Change = { $script:Map.schemaVersion = 2 } }
        @{ Case = 'scalar sources'; Change = { $script:Map.chapters[0].sources = $script:Map.chapters[0].sources[0] } }
        @{ Case = 'missing evidence'; Change = { $script:Map.chapters[0].applicability[0].uncertainties = @(@{ reason = 'Unclear'; evidence = @() }) } }
        @{ Case = 'fractional line'; Change = { $script:Map.chapters[0].content.startLine = 6.5 } }
    ) {
        & $Change
        Save-TestFocusMap
        { Invoke-TestFocusMap } | Should -Throw
        Test-Path -LiteralPath (Join-Path $script:Session 'focus-areas') | Should -BeFalse
    }

    It 'rejects invalid source or assignment data: <Case>' -ForEach @(
        @{ Case = 'duplicate chapter'; Change = { $script:Map.chapters[1].id = 'named-arguments' }; Error = '*duplicate chapter*' }
        @{ Case = 'duplicate category'; Change = { $script:Map.categories[1].id = 'scripts' }; Error = '*duplicate category*' }
        @{ Case = 'blank title'; Change = { $script:Map.categories[0].title = ' ' }; Error = '*category*' }
        @{ Case = 'unknown category'; Change = { $script:Map.chapters[0].categoryId = 'missing' }; Error = '*category*' }
        @{ Case = 'overlap'; Change = { $script:Map.chapters[1].content.startLine = 8 }; Error = '*Overlapping*chapter*' }
        @{ Case = 'past EOF'; Change = { $script:Map.chapters[0].content.endLine = 99 }; Error = '*line*' }
        @{ Case = 'reversed range'; Change = { $script:Map.chapters[0].content.endLine = 5 }; Error = '*line*' }
        @{ Case = 'wrong root'; Change = { $script:Map.chapters[0].content.root = 'instruction-set-source' }; Error = '*raw source*' }
        @{ Case = 'traversal'; Change = { $script:Map.chapters[0].content.path = '..\scoped.md' }; Error = '*path*' }
        @{ Case = 'absolute path'; Change = { $script:Map.chapters[0].content.path = 'C:\scoped.md' }; Error = '*path*' }
        @{ Case = 'missing file'; Change = { $script:Map.chapters[0].content.path = 'missing.md' }; Error = '*not found*' }
        @{ Case = 'incorrect spelling'; Change = { $script:Map.chapters[0].content.path = 'SCOPED.md' }; Error = '*exact spelling*' }
    ) {
        & $Change
        Save-TestFocusMap
        $result = Invoke-TestFocusNative @('validate-focus-area-map', '--session-state', $script:Session, '--map-path', $script:MapPath)
        $result.ExitCode | Should -Not -Be 0
        $result.Error | Should -Match '^[a-z][A-Za-z]+: '
    }

    It 'accepts partial worker maps but rejects incomplete merged coverage and empty categories' {
        $script:Map.chapters = @($script:Map.chapters[0])
        Save-TestFocusMap
        { Invoke-TestFocusMap } | Should -Throw
        $script:Map.categories = @($script:Map.categories[0])
        Save-TestFocusMap
        $partial = Invoke-TestFocusMap
        $partial.chapterCount | Should -Be 1
        $result = Invoke-TestFocusNative @('assemble-focus-areas', '--session-state', $script:Session, '--map-path', $script:MapPath)
        $result.ExitCode | Should -Not -Be 0
        $result.Error | Should -Match '^invalidInput: '
    }

    It 'handles heading-only, setext and unheaded guidance without heading reconstruction' {
        foreach ($text in @('### Heading only', "Setext heading`n===`nBody", 'Unheaded guidance')) {
            foreach ($root in @('instruction-set-source', 'instruction-set-raw')) {
                [IO.File]::WriteAllText((Join-Path $script:Session "$root\general.md"), $text)
            }
            $count = ($text -split "`n").Count
            $script:Map.chapters[3] = New-TestChapter 'general' 'general' 'general.md' 1 $count
            Save-TestFocusMap
            $documents = Get-TestFocusDocuments
            $output = $documents['focus-areas\focus-general.md']
            $output | Should -Match ([regex]::Escape(($text -split "`n")[0]))
            $output | Should -Match '<!-- end ss-review scope metadata -->'
            $output | Should -Not -Match "`r"
            if ($text.StartsWith('Setext')) { $output | Should -Match "Setext heading`n===" }
        }
    }

    It 'quotes embedded Markdown fences without rewriting their contents' {
        $text = "Scope example:`n``````powershell`nWrite-Output '`$u'`n``````"
        foreach ($root in @('instruction-set-source', 'instruction-set-raw')) {
            [IO.File]::WriteAllText((Join-Path $script:Session "$root\general.md"), $text)
        }
        $script:Map.chapters[3] = New-TestChapter 'general' 'general' 'general.md' 1 4
        $script:Map.chapters[3].applicability[0].declarations = @((New-TestSpan 'general.md' 1 4))
        Save-TestFocusMap
        $output = (Get-TestFocusDocuments)['focus-areas\focus-general.md']
        $output | Should -Match ([regex]::Escape(('````' + "`n$text`n" + '````')))
    }

    It 'enforces the category limit at complete assembly, not during worker categorization' {
        # Exercise the exact limit and its first rejected value from prepare-focus-areas.md.
        foreach ($count in @(128, 129)) {
            $text = (1..$count | ForEach-Object { "# Guideline $_" }) -join "`n"
            foreach ($root in @('instruction-set-source', 'instruction-set-raw')) {
                [IO.File]::WriteAllText((Join-Path $script:Session "$root\many.md"), $text)
            }
            $script:Map.categories = @(1..$count | ForEach-Object { @{ id = "category-$_"; title = "Category $_" } })
            $script:Map.chapters = @(1..$count | ForEach-Object { New-TestChapter "chapter-$_" "category-$_" 'many.md' $_ $_ })
            # Existing raw fixtures still require coverage, without increasing the category count.
            $script:Map.chapters += New-TestChapter 'scoped' 'category-1' 'scoped.md' 1 16
            $script:Map.chapters += New-TestChapter 'general' 'category-1' 'general.md' 1 3
            Save-TestFocusMap
            (Invoke-TestFocusMap).categoryCount | Should -Be $count
            if ($count -eq 128) {
                (Invoke-TestFocusMap -Complete).categoryCount | Should -Be $count
            } else {
                { Invoke-TestFocusMap -Complete } | Should -Throw
            }
        }
    }

    It 'assembles through the CLI, preserves outputs on invalid input, and removes obsolete categories on retry' {
        $arguments = @('--session-state', $script:Session, '--map-path', $script:MapPath)
        $validated = Invoke-TestFocusNative (@('validate-focus-area-map') + $arguments)
        $validated.ExitCode | Should -Be 0 -Because $validated.Error
        ($validated.Output | ConvertFrom-Json).status | Should -Be 'Valid'
        $assembled = Invoke-TestFocusNative (@('assemble-focus-areas') + $arguments)
        $assembled.ExitCode | Should -Be 0 -Because $assembled.Error
        $assembledOutput = $assembled.Output | ConvertFrom-Json
        $assembledOutput.status | Should -Be 'Assembled'
        $assembledOutput.chapterCount | Should -Be 4
        $assembledOutput.mapSha256 | Should -Be (Get-TestFocusMapSha256)
        $assembledOutput.mapSha256 | Should -Match '^[0-9a-f]{64}$'
        $assembledOutput.outputsSha256 | Should -Match '^[0-9a-f]{64}$'
        $catalog = Join-Path $script:Session 'instruction-set-categories.md'
        $before = [IO.File]::ReadAllText($catalog)
        $script:Map.chapters[0].content.endLine = 99
        Save-TestFocusMap
        (Invoke-TestFocusNative (@('assemble-focus-areas') + $arguments)).ExitCode | Should -Not -Be 0
        [IO.File]::ReadAllText($catalog) | Should -BeExactly $before

        $script:Map.chapters[0].content.endLine = 8
        $script:Map.chapters[3].categoryId = 'scripts'
        $script:Map.categories = @($script:Map.categories[0])
        Save-TestFocusMap
        (Invoke-TestFocusNative (@('assemble-focus-areas') + $arguments)).ExitCode | Should -Be 0
        Test-Path -LiteralPath (Join-Path $script:Session 'focus-areas\focus-general.md') | Should -BeFalse
    }

    # Native focus_area_map::tests::partial_swap_failures_restore_both_previous_artifacts
    # verifies rollback after an installation failure.

    It 'rejects linked inputs and outputs without writing through them' {
        $outside = Join-Path $TestDrive 'outside'
        New-Item -ItemType Directory -Path $outside | Out-Null
        $marker = Join-Path $outside 'marker.md'
        Set-Content -LiteralPath $marker -Value 'Keep outside content.'
        # Junctions are available without elevation on Windows; use ordinary symlinks elsewhere.
        $linkType = if ($IsWindows) { 'Junction' } else { 'SymbolicLink' }
        $link = Join-Path $script:Session 'instruction-set-raw\linked'
        New-Item -ItemType $linkType -Path $link -Target $outside | Out-Null
        { Invoke-TestFocusMap } | Should -Throw
        Remove-Item -LiteralPath $link
        $outputLink = Join-Path $script:Session 'focus-areas'
        New-Item -ItemType $linkType -Path $outputLink -Target $outside | Out-Null
        try {
            { Invoke-TestFocusMap -Complete } | Should -Throw
            (Get-Content -LiteralPath $marker -Raw).Trim() | Should -BeExactly 'Keep outside content.'
        } finally {
            Remove-Item -LiteralPath $outputLink
        }
    }

    It 'rejects positional arguments and missing mandatory parameters without waiting for input' {
        (Invoke-TestFocusNative @('validate-focus-area-map', $script:Session, $script:MapPath)).ExitCode | Should -Not -Be 0
        (Invoke-TestFocusNative @('assemble-focus-areas', '--map-path', $script:MapPath)).ExitCode | Should -Not -Be 0
    }

    It 'assembles worker maps through prepared append, regroup and correction commands' {
        $merged = Join-Path $script:Session 'merged-map.json'
        $arguments = @('update-focus-area-map', '--session-state', $script:Session, '--path', $merged, '--operation', 'append', '--input-path', $script:MapPath)
        foreach ($attempt in 1..2) {
            $run = Invoke-TestFocusNative $arguments
            $run.ExitCode | Should -Be 0 -Because $run.Error
            ($run.Output | ConvertFrom-Json).chapterCount | Should -Be 4
        }
        $run = Invoke-TestFocusNative @(
            'update-focus-area-map', '--session-state', $script:Session, '--path', $merged, '--operation', 'regroup',
            '--category-id', 'general', '--new-category-id', 'scripts', '--title', 'Script contracts'
        )
        $run.ExitCode | Should -Be 0 -Because $run.Error
        (Invoke-TestFocusMap -Path $merged -Complete).categoryCount | Should -Be 1
        $combined = Get-Content -LiteralPath $merged -Raw | ConvertFrom-Json
        $combined.categories.Count | Should -Be 1
        $combined.chapters[3].applicability[0].effectiveScope | Should -BeExactly 'No explicit restriction; interpret the guideline in context.'
        $script:Map.categories = @($script:Map.categories[0])
        $script:Map.chapters = @($script:Map.chapters[0])
        $script:Map.chapters[0].applicability[0].effectiveScope = 'Corrected scope judgment.'
        Save-TestFocusMap
        $run = Invoke-TestFocusNative @(
            'update-focus-area-map', '--session-state', $script:Session, '--path', $merged, '--operation', 'replace', '--input-path', $script:MapPath
        )
        $run.ExitCode | Should -Be 0 -Because $run.Error
        (Invoke-TestFocusMap -Path $merged -Complete).chapterCount | Should -Be 4
        $combined = Get-Content -LiteralPath $merged -Raw | ConvertFrom-Json
        $combined.chapters.Count | Should -Be 4
        $combined.chapters[0].applicability[0].effectiveScope | Should -BeExactly 'Corrected scope judgment.'
    }

    It 'validates inherited reference chains and rejects invalidated sources without changing published artifacts' {
        foreach ($name in @('parent.md', 'child.md')) {
            [IO.File]::WriteAllText((Join-Path $script:Session "instruction-set-raw\$name"), "Guidance $name.")
        }
        Remove-Item -LiteralPath (Join-Path $script:Session 'focus-area-expansion-status.json')
        $null = Invoke-TestExpansion Initialize
        $declaration = New-TestSpan 'scoped.md' 1 4 'instruction-set-source'
        $parent = @{
            id = 'parent'; uri = 'https://example.invalid/parent'
            referrers = @(@{ parentId = $null; source = New-TestSpan 'scoped.md' 4 4 'instruction-set-source'; scope = 'Scripts'; declarations = @($declaration) })
        }
        $child = @{
            id = 'child'; uri = 'https://example.invalid/child'
            referrers = @(@{ parentId = 'parent'; source = New-TestSpan 'parent.md' 1 1; scope = 'Nested'; declarations = @() })
        }
        $null = Invoke-TestExpansion Register $parent
        $null = Invoke-TestExpansion Complete @{ referenceId = 'parent'; outputs = @('parent.md'); error = $null }
        $null = Invoke-TestExpansion Register $child
        $null = Invoke-TestExpansion Complete @{ referenceId = 'child'; outputs = @('child.md'); error = $null }
        $read = Invoke-TestExpansion Read -ReferenceId 'child'
        $read.contexts.Count | Should -Be 1
        $read.contexts[0].chain.Count | Should -Be 2
        (Invoke-TestExpansion Finalize).state | Should -Be 'Complete'

        foreach ($name in @('parent', 'child')) {
            $chapter = New-TestChapter $name 'scripts' "$name.md" 1 1
            $chapter.sources = @((New-TestSpan "$name.md" 1 1))
            $chapter.applicability[0].declarations = @($declaration)
            $chapter.applicability[0].origins = @('https://example.invalid/parent')
            if ($name -eq 'child') { $chapter.applicability[0].origins += 'https://example.invalid/child' }
            $script:Map.chapters += $chapter
        }
        Save-TestFocusMap
        $documents = Get-TestFocusDocuments
        $catalog = Join-Path $script:Session 'instruction-set-categories.md'
        $before = [IO.File]::ReadAllText($catalog)
        $script:Map.chapters[-1].applicability[0].origins = @('https://example.invalid/parent')
        Save-TestFocusMap
        { Invoke-TestFocusMap -Complete } | Should -Throw
        [IO.File]::ReadAllText($catalog) | Should -BeExactly $before
        $script:Map.chapters[-1].applicability[0].origins += 'https://example.invalid/child'
        Save-TestFocusMap
        [IO.File]::WriteAllText((Join-Path $script:Session 'instruction-set-raw\parent.md'), '')
        { Invoke-TestFocusMap -Complete } | Should -Throw
        [IO.File]::ReadAllText($catalog) | Should -BeExactly $before
        [IO.File]::ReadAllText((Join-Path $script:Session 'focus-areas\focus-scripts.md')) |
            Should -BeExactly $documents['focus-areas\focus-scripts.md']
    }

    It 'scopes fragment-anchored reference outputs to overlapping chapters during assembly' {
        $multiSection = @(
            '# Stable target'
            'Use latest stable.'
            '# Strict mode'
            'Enable strict mode.'
        ) -join "`n"
        [IO.File]::WriteAllText((Join-Path $script:Session 'instruction-set-raw\ps.md'), "$multiSection`n")
        [IO.File]::WriteAllText((Join-Path $script:Session 'instruction-set-source\ps.md'), "$multiSection`n")
        Remove-Item -LiteralPath (Join-Path $script:Session 'focus-area-expansion-status.json')
        $null = Invoke-TestExpansion Initialize
        $declaration = New-TestSpan 'scoped.md' 1 4 'instruction-set-source'
        $uri = 'file:///ps.md#strict-mode'
        $null = Invoke-TestExpansion Register @{
            id = 'ps-strict'
            uri = $uri
            referrers = @(@{
                parentId = $null
                source = New-TestSpan 'scoped.md' 4 4 'instruction-set-source'
                scope = 'Agent workflows.'
                declarations = @($declaration)
            })
        }
        $null = Invoke-TestExpansion Complete @{
            referenceId = 'ps-strict'
            outputs = @(@{ path = 'ps.md'; startLine = 3; endLine = 4 })
            error = $null
        }
        (Invoke-TestExpansion Finalize).state | Should -Be 'Complete'

        $stable = New-TestChapter 'ps-stable' 'scripts' 'ps.md' 1 2
        $stable.sources = @((New-TestSpan 'ps.md' 1 2 'instruction-set-source'))
        $strict = New-TestChapter 'ps-strict' 'scripts' 'ps.md' 3 4
        $strict.sources = @((New-TestSpan 'ps.md' 3 4 'instruction-set-source'))
        $strict.applicability += @{
            effectiveScope = 'Agent workflows.'
            declarations = @($declaration)
            origins = @($uri)
            uncertainties = @()
        }
        $script:Map.chapters += $stable
        $script:Map.chapters += $strict
        Save-TestFocusMap
        $documents = Get-TestFocusDocuments
        $documents['focus-areas\focus-scripts.md'] | Should -Match 'Enable strict mode\.'

        $script:Map.chapters[-1].applicability = @($script:Map.chapters[-1].applicability[0])
        Save-TestFocusMap
        { Invoke-TestFocusMap -Complete } | Should -Throw
    }

    It 'preserves assembled path scopes in the semantic catalog' {
        foreach ($chapter in $script:Map.chapters[0..2]) {
            $chapter.applicability[0]['pathScope'] = @{ base = '.'; include = @('**/*.ps1') }
        }
        Save-TestFocusMap
        $null = Get-TestFocusDocuments
        $catalogFocusAreas = Join-Path $script:Session 'catalog-focus-areas'
        Copy-Item -LiteralPath (Join-Path $script:Session 'focus-areas') `
            -Destination $catalogFocusAreas -Recurse
        $source = Invoke-TestFocusNative @(
            'prepare-source', '--session-state', $script:Session, '--kind', 'directorySnapshot',
            '--source-root', $script:Session
        )
        $source.ExitCode | Should -Be 0 -Because $source.Error
        $inventory = Join-Path $script:Session 'inventory.json'
        $groups = Join-Path $script:Session 'groups.json'
        $scope = Join-Path $script:Session 'scope.md'
        $overview = Join-Path $script:Session 'overview.md'
        [IO.File]::WriteAllText($scope, 'Review mode: change')
        [IO.File]::WriteAllText($overview, 'One PowerShell review group.')
        $file = @{ path = (Join-Path $script:Session 'src/example.ps1'); sizeBytes = 1; change = 'modified' }
        [IO.File]::WriteAllText($inventory, (ConvertTo-Json -InputObject @($file) -Depth 20 -Compress), [Text.UTF8Encoding]::new($false))
        [IO.File]::WriteAllText($groups, (ConvertTo-Json -InputObject @(@{ groupId = 'group-1'; files = @($file) }) -Depth 20 -Compress), [Text.UTF8Encoding]::new($false))
        $result = Invoke-TestFocusNative @(
            'create-review-filter', '--scope-path', $scope, '--overview-path', $overview,
            '--inventory-path', $inventory, '--file-groups-path', $groups,
            '--focus-area-directory', $catalogFocusAreas,
            '--output-directory', (Join-Path $script:Session 'review-filter'),
            '--repository-root', $script:Session,
            '--session-state', $script:Session
        )
        $result.ExitCode | Should -Be 0 -Because $result.Error
        $filter = $result.Output | ConvertFrom-Json
        [IO.File]::ReadAllText($filter.catalogPath) | Should -Match 'Path criteria: \.: \*\*/\*\.ps1'
    }

    It 'recovers a late fragment referral through fenced reopen, boundary repair, and fresh verification' {
        $realSession = $script:Session
        $originalInstructions = $env:COPILOT_CUSTOM_INSTRUCTIONS_DIRS
        $env:COPILOT_CUSTOM_INSTRUCTIONS_DIRS = ''
        try {
            $snapshot = Invoke-TestFocusNative @(
                'snapshot-instructions', '--session-state', $realSession, '--skill-root', $script:Skill
            )
            $snapshot.ExitCode | Should -Be 0 -Because $snapshot.Error
            $source = $snapshot.Output | ConvertFrom-Json
            $cacheArguments = @(
                '--skill-root', $script:Skill,
                '--recipe-path', (Join-Path $script:Skill 'prepare-focus-areas.md'),
                '--cache-directory', (Join-Path $TestDrive 'late-referral-cache'),
                '--generator-profile', 'test',
                '--freshness-days', '7',
                '--now-utc', '2026-10-06T12:00:00Z'
            )
            $restore = Invoke-TestFocusNative (@(
                'restore-focus-area-cache', '--session-state', $realSession,
                '--input-directory', $source.sourceDirectory
            ) + $cacheArguments)
            $restore.ExitCode | Should -Be 0 -Because $restore.Error
            $restoration = $restore.Output | ConvertFrom-Json
            $restoration.status | Should -Be 'Miss'

            $begin = Invoke-TestFocusNative @(
                'begin-focus-area-generation', "--session-state=$realSession",
                '--preparation-identity', $restoration.preparationIdentity
            )
            $begin.ExitCode | Should -Be 0 -Because $begin.Error
            $generation = $begin.Output | ConvertFrom-Json
            $script:Session = $generation.sessionState
            $script:MapPath = Join-Path $script:Session 'focus-area-map.json'
            $null = Invoke-TestExpansion Initialize
            (Invoke-TestExpansion Finalize).state | Should -Be 'Complete'

            $rawRoot = Join-Path $script:Session 'instruction-set-raw'
            $files = @(
                Get-ChildItem -LiteralPath $rawRoot -Recurse -File |
                    Sort-Object FullName
            )
            $targetFile = $files | Where-Object {
                @([IO.File]::ReadAllLines($_.FullName)).Count -gt 1
            } | Select-Object -First 1
            $targetFile | Should -Not -BeNullOrEmpty
            $targetPath = [IO.Path]::GetRelativePath($rawRoot, $targetFile.FullName)
            $chapters = @()
            foreach ($file in $files) {
                $relative = [IO.Path]::GetRelativePath($rawRoot, $file.FullName)
                $lines = @([IO.File]::ReadAllLines($file.FullName))
                if (-not @($lines | Where-Object {
                        -not [string]::IsNullOrWhiteSpace($_)
                    }).Count) {
                    continue
                }
                $chapters += New-TestChapter "chapter-$($chapters.Count)" 'all' `
                    $relative 1 $lines.Count
            }
            $script:Map = [ordered]@{
                schemaVersion = 1
                categories = @(@{ id = 'all'; title = 'All guidance' })
                chapters = $chapters
            }
            Save-TestFocusMap
            $assembled = Invoke-TestFocusNative @(
                'assemble-focus-areas', '--session-state', $script:Session,
                '--map-path', $script:MapPath
            )
            $assembled.ExitCode | Should -Be 0 -Because $assembled.Error

            $reopen = Invoke-TestFocusNative @(
                'reopen-focus-area-expansion', "--session-state=$realSession",
                '--generation-id', $generation.generationId
            )
            $reopen.ExitCode | Should -Be 0 -Because $reopen.Error
            ($reopen.Output | ConvertFrom-Json).state | Should -Be 'Unknown'

            $targetLines = @([IO.File]::ReadAllLines($targetFile.FullName))
            $targetUri = "file:///$($targetPath.Replace('\', '/'))#late-exception"
            $null = Invoke-TestExpansion Register @{
                id = 'late-fragment'
                uri = $targetUri
                referrers = @(@{
                    parentId = $null
                    source = New-TestSpan $targetPath 1 1 'instruction-set-source'
                    scope = 'Late exception scope.'
                    declarations = @()
                })
            }
            $null = Invoke-TestExpansion Complete @{
                referenceId = 'late-fragment'
                outputs = @(@{
                    path = $targetPath
                    startLine = 2
                    endLine = $targetLines.Count
                })
                error = $null
            }
            (Invoke-TestExpansion Finalize).state | Should -Be 'Complete'

            $targetChapter = @($script:Map.chapters | Where-Object {
                    $_.content.path -ceq $targetPath
                })[0]
            $targetChapter.content.endLine = 1
            $targetChapter.sources[0].endLine = 1
            $replacementPath = Join-Path $script:Session 'boundary-replacement.json'
            @{
                schemaVersion = 1
                categories = @(@{ id = 'all'; title = 'All guidance' })
                chapters = @($targetChapter)
            } | ConvertTo-Json -Depth 30 | Set-Content -LiteralPath $replacementPath
            $replace = Invoke-TestFocusNative @(
                'update-focus-area-map', '--session-state', $script:Session,
                '--path', $script:MapPath, '--operation', 'replace',
                '--input-path', $replacementPath
            )
            $replace.ExitCode | Should -Be 0 -Because $replace.Error

            $fragmentChapter = New-TestChapter 'late-fragment-chapter' 'all' `
                $targetPath 2 $targetLines.Count
            $fragmentChapter.applicability += @{
                effectiveScope = 'Late exception scope.'
                declarations = @((New-TestSpan $targetPath 1 1 'instruction-set-source'))
                origins = @($targetUri)
                uncertainties = @()
            }
            $appendPath = Join-Path $script:Session 'boundary-append.json'
            @{
                schemaVersion = 1
                categories = @(@{ id = 'all'; title = 'All guidance' })
                chapters = @($fragmentChapter)
            } | ConvertTo-Json -Depth 30 | Set-Content -LiteralPath $appendPath
            $append = Invoke-TestFocusNative @(
                'update-focus-area-map', '--session-state', $script:Session,
                '--path', $script:MapPath, '--operation', 'append',
                '--input-path', $appendPath
            )
            $append.ExitCode | Should -Be 0 -Because $append.Error

            $reassembled = Invoke-TestFocusNative @(
                'assemble-focus-areas', '--session-state', $script:Session,
                '--map-path', $script:MapPath
            )
            $reassembled.ExitCode | Should -Be 0 -Because $reassembled.Error
            $comparison = Invoke-TestFocusNative @(
                'inspect-focus-area-map', '--session-state', $script:Session,
                '--map-path', $script:MapPath, '--mode', 'compare', '--limit', '50'
            )
            $comparison.ExitCode | Should -Be 0 -Because $comparison.Error
            ($comparison.Output | ConvertFrom-Json).status | Should -Be 'Matched'
            $verification = Record-TestScopeVerification -GenerationId $generation.generationId
            $verification.complete | Should -BeTrue

            $publish = Invoke-TestFocusNative @(
                'publish-focus-area-generation', "--session-state=$realSession"
            )
            $publish.ExitCode | Should -Be 0 -Because $publish.Error
            ($publish.Output | ConvertFrom-Json).status | Should -Be 'Published'
        } finally {
            $script:Session = $realSession
            $env:COPILOT_CUSTOM_INSTRUCTIONS_DIRS = $originalInstructions
        }
    }

    It 'merges category shard records, omissions and a clean finalizer' {
        $snapshot = Invoke-TestFocusNative @(
            'snapshot-instructions', '--session-state', $script:Session,
            '--skill-root', $script:Skill
        )
        $snapshot.ExitCode | Should -Be 0 -Because $snapshot.Error
        $snapshot = $snapshot.Output | ConvertFrom-Json
        $restore = Invoke-TestFocusNative @(
            'restore-focus-area-cache', '--session-state', $script:Session,
            '--input-directory', $snapshot.sourceDirectory,
            '--skill-root', $script:Skill,
            '--recipe-path', (Join-Path $script:Skill 'prepare-focus-areas.md'),
            '--cache-directory', (Join-Path $TestDrive 'shard-merge-cache'),
            '--generator-profile', 'test',
            '--freshness-days', '7',
            '--now-utc', '2026-10-06T12:00:00Z'
        )
        $restore.ExitCode | Should -Be 0 -Because $restore.Error
        $restoration = $restore.Output | ConvertFrom-Json
        $begin = Invoke-TestFocusNative @(
            'begin-focus-area-generation', '--session-state', $script:Session,
            '--preparation-identity', $restoration.preparationIdentity
        )
        $begin.ExitCode | Should -Be 0 -Because $begin.Error
        $generation = $begin.Output | ConvertFrom-Json
        $script:Session = $generation.sessionState
        $script:MapPath = Join-Path $script:Session 'focus-area-map.json'
        $rawRoot = Join-Path $script:Session 'instruction-set-raw'
        Remove-Item -LiteralPath $rawRoot -Recurse -Force
        [void] [IO.Directory]::CreateDirectory($rawRoot)
        [IO.File]::WriteAllText((Join-Path $rawRoot 'scoped.md'), $script:ScopedText.Replace("`n", "`r`n"))
        [IO.File]::WriteAllText((Join-Path $rawRoot 'general.md'), "# General`r`n`r`nKeep names clear.`r`n")
        $sourceRoot = Join-Path $script:Session 'instruction-set-source'
        Remove-Item -LiteralPath $sourceRoot -Recurse -Force
        [void] [IO.Directory]::CreateDirectory($sourceRoot)
        [IO.File]::WriteAllText((Join-Path $sourceRoot 'scoped.md'), $script:ScopedText)
        [IO.File]::WriteAllText((Join-Path $sourceRoot 'general.md'), "# General`n`nKeep names clear.`n")
        Save-TestFocusMap
        $null = Invoke-TestExpansion Initialize
        (Invoke-TestExpansion Finalize).state | Should -Be 'Complete'

        $assembled = Invoke-TestFocusNative @(
            'assemble-focus-areas', '--session-state', $script:Session,
            '--map-path', $script:MapPath
        )
        $assembled.ExitCode | Should -Be 0 -Because $assembled.Error

        $allChapters = @()
        foreach ($categoryId in @('scripts', 'general')) {
            $inspection = Invoke-TestFocusNative @(
                'inspect-focus-area-map', '--session-state', $script:Session,
                '--map-path', $script:MapPath, '--mode', 'chapters',
                '--category-id', $categoryId, '--include-text', '--limit', '10'
            )
            $inspection.ExitCode | Should -Be 0 -Because $inspection.Error
            $page = $inspection.Output | ConvertFrom-Json
            $chapters = @($page.chapters | ForEach-Object {
                @{
                    chapterId = $_.id
                    observedDigest = $_.chapterDigest
                    verdict = 'verified'
                    note = 'Shard verified the current chapter digest.'
                }
            })
            $allChapters += $chapters
            $input = Join-Path $script:Session "scope-verification-$categoryId.json"
            $appendOmissions = @(if ($categoryId -eq 'general') {
                'Cross-category omission requires final review.'
            })
            @{
                chapters = $chapters
                appendOmissions = $appendOmissions
                summary = "Verified $categoryId."
            } | ConvertTo-Json -Depth 20 | Set-Content -LiteralPath $input
            $record = Invoke-TestFocusNative @(
                'update-focus-area-verification', '--session-state', $script:Session,
                '--map-path', $script:MapPath, '--operation', 'record',
                '--generation-id', $generation.generationId, '--input-path', $input
            )
            $record.ExitCode | Should -Be 0 -Because $record.Error
        }

        $status = Invoke-TestFocusNative @(
            'update-focus-area-verification', '--session-state', $script:Session,
            '--map-path', $script:MapPath, '--operation', 'status'
        )
        $status.ExitCode | Should -Be 0 -Because $status.Error
        $status = $status.Output | ConvertFrom-Json
        $status.remainingCount | Should -Be 0
        @($status.omissions).Count | Should -Be 1
        $status.summary | Should -Be 'Verified general.'

        $comparison = Invoke-TestFocusNative @(
            'inspect-focus-area-map', '--session-state', $script:Session,
            '--map-path', $script:MapPath, '--mode', 'compare', '--limit', '50'
        )
        $comparison.ExitCode | Should -Be 0 -Because $comparison.Error
        $comparison = $comparison.Output | ConvertFrom-Json
        $finalizer = Join-Path $script:Session 'scope-verification-finalizer.json'
        @{
            chapters = @()
            verdict = 'clean'
            mapSha256 = $comparison.mapSha256
            outputsSha256 = $comparison.outputsSha256
            omissions = @()
            summary = 'Shard observations and map-wide omissions are complete.'
        } | ConvertTo-Json -Depth 20 | Set-Content -LiteralPath $finalizer
        $clean = Invoke-TestFocusNative @(
            'update-focus-area-verification', '--session-state', $script:Session,
            '--map-path', $script:MapPath, '--operation', 'record',
            '--generation-id', $generation.generationId, '--input-path', $finalizer
        )
        $clean.ExitCode | Should -Be 0 -Because $clean.Error
        $clean = $clean.Output | ConvertFrom-Json
        $clean.complete | Should -BeTrue
        $clean.omissions.Count | Should -Be 0
        $clean.summary | Should -Be 'Shard observations and map-wide omissions are complete.'
    }

    It 'round trips assembled artifacts through the cache without requiring categorization intermediates' {
        $realSession = $script:Session
        $originalInstructions = $env:COPILOT_CUSTOM_INSTRUCTIONS_DIRS
        # Snapshot only the skill's built-in inputs; the fixture must not depend on user settings.
        $env:COPILOT_CUSTOM_INSTRUCTIONS_DIRS = ''
        try {
            $snapshot = Invoke-TestFocusNative @('snapshot-instructions', '--session-state', $realSession, '--skill-root', $script:Skill)
            $snapshot.ExitCode | Should -Be 0 -Because $snapshot.Error
            $source = $snapshot.Output | ConvertFrom-Json
            $cacheArguments = @(
                '--skill-root', $script:Skill,
                '--recipe-path', (Join-Path $script:Skill 'prepare-focus-areas.md'),
                '--cache-directory', (Join-Path $TestDrive 'cache'),
                '--generator-profile', 'test',
                '--freshness-days', '7',
                '--now-utc', '2026-10-06T12:00:00Z'
            )
            $initial = Invoke-TestFocusNative (@(
                'restore-focus-area-cache', '--session-state', $realSession, '--input-directory', $source.sourceDirectory
            ) + $cacheArguments)
            $initial.ExitCode | Should -Be 0 -Because $initial.Error
            $restoration = $initial.Output | ConvertFrom-Json
            $restoration.status | Should -Be 'Miss'
            $identity = $restoration.preparationIdentity
            $identity | Should -Not -BeNullOrEmpty
            $begin = Invoke-TestFocusNative @(
                'begin-focus-area-generation', "--session-state=$realSession",
                '--preparation-identity', $identity
            )
            $begin.ExitCode | Should -Be 0 -Because $begin.Error
            $generation = $begin.Output | ConvertFrom-Json
            $script:Session = $generation.sessionState
            $script:MapPath = Join-Path $script:Session 'focus-area-map.json'
            $null = Invoke-TestExpansion Initialize
            $null = Invoke-TestExpansion Finalize
            $rawRoot = Join-Path $script:Session 'instruction-set-raw'
            $files = @(Get-ChildItem -LiteralPath $rawRoot -Recurse -File | Sort-Object FullName)
            $chapters = @()
            foreach ($file in $files) {
                $lines = [IO.File]::ReadAllLines($file.FullName)
                if (-not ($lines | Where-Object { -not [string]::IsNullOrWhiteSpace($_) })) { continue }
                $relative = [IO.Path]::GetRelativePath($rawRoot, $file.FullName)
                $chapters += New-TestChapter "chapter-$($chapters.Count)" 'all' $relative 1 $lines.Count
            }
            $chapters.Count | Should -BeGreaterThan 0
            $script:Map = [ordered]@{
                schemaVersion = 1
                categories = @(@{ id = 'all'; title = 'All guidance' })
                chapters = $chapters
            }
            Save-TestFocusMap
            $documents = Get-TestFocusDocuments
            $verification = Record-TestScopeVerification -GenerationId $generation.generationId
            $verification.complete | Should -BeTrue
            $publish = Invoke-TestFocusNative @('publish-focus-area-generation', "--session-state=$realSession")
            $publish.ExitCode | Should -Be 0 -Because $publish.Error
            ($publish.Output | ConvertFrom-Json).status | Should -Be 'Published'
            $validation = Invoke-TestFocusNative @(
                'validate-focus-area-artifacts', '--session-state', $realSession
            )
            $validation.ExitCode | Should -Be 0 -Because $validation.Error
            ($validation.Output | ConvertFrom-Json).status | Should -Be 'Valid'
            $save = Invoke-TestFocusNative @(
                'save-focus-area-cache', '--session-state', $realSession, '--now-utc', '2026-10-06T12:00:00Z'
            )
            $save.ExitCode | Should -Be 0 -Because $save.Error
            ($save.Output | ConvertFrom-Json).status | Should -Be 'Stored' -Because $save.Output
            $restored = Join-Path $TestDrive 'restored'
            [void] [IO.Directory]::CreateDirectory($restored)
            $nextSnapshot = Invoke-TestFocusNative @('snapshot-instructions', '--session-state', $restored, '--skill-root', $script:Skill)
            $nextSnapshot.ExitCode | Should -Be 0 -Because $nextSnapshot.Error
            $nextSource = $nextSnapshot.Output | ConvertFrom-Json
            $restore = Invoke-TestFocusNative (@(
                'restore-focus-area-cache', '--session-state', $restored, '--input-directory', $nextSource.sourceDirectory
            ) + $cacheArguments)
            $restore.ExitCode | Should -Be 0 -Because $restore.Error
            $hit = $restore.Output | ConvertFrom-Json
            $hit.status | Should -Be 'Hit'
            $validation = Invoke-TestFocusNative @(
                'validate-focus-area-artifacts', '--session-state', $restored
            )
            $validation.ExitCode | Should -Be 0 -Because $validation.Error
            ($validation.Output | ConvertFrom-Json).status | Should -Be 'Valid'
            foreach ($path in $documents.Keys) {
                [IO.File]::ReadAllText((Join-Path $restored $path)) | Should -BeExactly $documents[$path]
            }
            Test-Path -LiteralPath (Join-Path $restored 'focus-area-map.json') | Should -BeFalse
        } finally {
            $script:Session = $realSession
            $env:COPILOT_CUSTOM_INSTRUCTIONS_DIRS = $originalInstructions
        }
    }
}
