#Requires -Version 7.6

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $true

BeforeAll {
    $script:Native = (Get-Command ss-ai -CommandType Application -ErrorAction Stop | Select-Object -First 1).Source
    $script:Root = Join-Path $TestDrive ('tracker-azure-' + [guid]::NewGuid().ToString('N'))
    $script:EmptyPath = Join-Path $script:Root 'no providers'
    [void] [IO.Directory]::CreateDirectory($script:EmptyPath)

    # Local validation cannot fall through to a real Azure CLI.
    function Invoke-TrackerAzure {
        param([string] $Directory, [string[]] $Extra)
        [void] [IO.Directory]::CreateDirectory($Directory)
        $start = [Diagnostics.ProcessStartInfo]::new($script:Native)
        $start.WorkingDirectory = $Directory
        $start.UseShellExecute = $false
        $start.RedirectStandardOutput = $true
        $start.RedirectStandardError = $true
        $start.Environment['PATH'] = $script:EmptyPath
        foreach ($arg in @('review', 'publish-tracker-items',
                '--url', 'https://dev.azure.com/contoso/Example%20Project',
                '--approved-findings-path', 'approved 雪.json', '--cache-diagnostics-path', 'diagnostics 雪.json',
                '--output-directory', 'out 雪', '--now-utc', '2026-01-01T00:00:00Z') + $Extra) {
            $start.ArgumentList.Add($arg)
        }
        $process = [Diagnostics.Process]::Start($start)
        try {
            $out = $process.StandardOutput.ReadToEndAsync()
            $err = $process.StandardError.ReadToEndAsync()
            $process.WaitForExit()
            @{ exit = $process.ExitCode; output = $out.GetAwaiter().GetResult(); error = $err.GetAwaiter().GetResult() }
        } finally { $process.Dispose() }
    }

    function Write-TrackerJson {
        param([string] $Path, [object] $Value)
        [IO.File]::WriteAllText($Path, (ConvertTo-Json -InputObject $Value -Depth 30 -Compress),
            [Text.UTF8Encoding]::new($false))
    }

    function New-TrackerFixture {
        $work = Join-Path $script:Root ([guid]::NewGuid().ToString('N'))
        [void] [IO.Directory]::CreateDirectory($work)
        $finding = @{
            schemaVersion = 1; id = 'F-1'; sourceFindingIds = @('F-1'); origin = 'reviewer'
            title = 'Finding 雪'; description = 'A meaningful description.'
            reasoning = 'Reason'; consequence = 'Impact'; recommendedAction = 'Fix'
            anchor = @{ kind = 'file'; path = 'src/lib.rs' }
        }
        Write-TrackerJson -Path (Join-Path $work 'approved 雪.json') -Value @{
            schemaVersion = 2; target = $null; reviewedSourceCommit = $null
            reviewedMergeBaseCommit = $null; reviewedContextHash = $null; findings = @($finding)
        }
        Write-TrackerJson -Path (Join-Path $work 'diagnostics 雪.json') -Value @{}
        return $work
    }
}

AfterAll {
    if ([IO.Directory]::Exists($script:Root)) { [IO.Directory]::Delete($script:Root, $true) }
}

Describe 'Azure tracker command preflight' {
    It 'rejects <Case> before output or provider access' -ForEach @(
        @{ Case = 'missing type'; TestArgs = @('--area-path', 'Example Project'); Expected = '*requires a work item type*' }
        @{ Case = 'missing area'; TestArgs = @('--work-item-type', 'Bug'); Expected = '*requires an area path*' }
        @{ Case = 'another project root'; TestArgs = @('--work-item-type', 'Bug', '--area-path', 'Other\Core'); Expected = '*rooted at the tracker project*' }
        @{ Case = 'empty area segments'; TestArgs = @('--work-item-type', 'Bug', '--area-path', '\\'); Expected = '*area path*' }
    ) {
        $work = Join-Path $script:Root ([guid]::NewGuid().ToString('N'))
        $result = Invoke-TrackerAzure -Directory $work -Extra $TestArgs
        $result.exit | Should -Not -Be 0
        $result.output | Should -BeExactly ''
        $result.error | Should -Match '^invalidInput: '
        [IO.Directory]::Exists((Join-Path $work 'out 雪')) | Should -BeFalse
    }

    It 'accepts a case-insensitive project root before reading named input' {
        $canonical = New-TrackerFixture
        $differentCase = $canonical + '-case'
        Copy-Item -LiteralPath $canonical -Destination $differentCase -Recurse
        $canonicalResult = Invoke-TrackerAzure -Directory $canonical -Extra @(
            '--work-item-type', 'Bug', '--area-path', 'Example Project\Core'
        )
        $caseResult = Invoke-TrackerAzure -Directory $differentCase -Extra @(
            '--work-item-type', 'Bug', '--area-path', 'EXAMPLE PROJECT\Core'
        )

        $canonicalResult.exit | Should -Not -Be 0
        $caseResult.exit | Should -Be $canonicalResult.exit
        $canonicalResult.output | Should -BeExactly $caseResult.output
        $canonicalCategory = ([regex]::Match(
            $canonicalResult.error, '^(?<category>[a-z][A-Za-z]+): '
        )).Groups['category'].Value
        $caseCategory = ([regex]::Match(
            $caseResult.error, '^(?<category>[a-z][A-Za-z]+): '
        )).Groups['category'].Value
        $canonicalCategory | Should -Not -BeNullOrEmpty
        $canonicalCategory | Should -Not -BeExactly 'invalidInput'
        $caseCategory | Should -BeExactly $canonicalCategory
    }
}
