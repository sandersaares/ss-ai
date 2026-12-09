#Requires -Version 7.6
#Requires -Modules @{ ModuleName = 'Pester'; ModuleVersion = '5.5.0' }

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $true

BeforeAll {
    $script:Repository = Split-Path -Parent (Split-Path -Parent $PSScriptRoot)
    $script:Manifest = Join-Path $script:Repository 'tests\ss-cargo-deps-tidy\fixtures\virtual-workspace\Cargo.toml'
    $utility = Get-Command -Name ss-ai -CommandType Application -All -ErrorAction SilentlyContinue |
        Select-Object -First 1
    if (-not $utility) {
        throw "Native utility 'ss-ai' was not found on PATH."
    }
    $script:UtilityPath = $utility.Path
}

Describe 'Native Cargo inventory CLI contract' {
    It 'emits the complete inventory object to stdout when output is omitted' {
        $json = & $script:UtilityPath cargo inventory --workspace-manifest $script:Manifest
        $LASTEXITCODE | Should -Be 0
        $inventory = ($json | Out-String | ConvertFrom-Json)
        $inventory.PSObject.Properties.Name | Should -Contain 'workspaceRoot'
        $inventory.PSObject.Properties.Name | Should -Contain 'workspaceManifest'
        $inventory.PSObject.Properties.Name | Should -Contain 'memberManifests'
        $inventory.PSObject.Properties.Name | Should -Contain 'scannedAt'
        $inventory.PSObject.Properties.Name | Should -Contain 'dependencies'
    }

    It 'writes complete UTF-8 JSON and emits only the small file summary' {
        $output = Join-Path $TestDrive 'inventory.json'
        $summaryJson = & $script:UtilityPath cargo inventory --workspace-manifest $script:Manifest --output-path $output
        $LASTEXITCODE | Should -Be 0
        $summary = ($summaryJson | Out-String | ConvertFrom-Json)
        [IO.Path]::IsPathFullyQualified($summary.outputPath) | Should -BeTrue
        # Canonical paths can have a verbatim Windows prefix or resolve a parent symlink.
        [IO.File]::ReadAllText($summary.outputPath) | Should -BeExactly ([IO.File]::ReadAllText($output))
        [long]$summary.memberCount | Should -BeGreaterThan 0
        [long]$summary.dependencyCount | Should -BeGreaterThan -1

        $inventory = Get-Content -LiteralPath $output -Raw | ConvertFrom-Json
        $inventory.PSObject.Properties.Name | Should -Contain 'dependencies'
        $inventory.dependencies.Count | Should -Be $summary.dependencyCount
    }

    It 'defaults the workspace manifest to Cargo.toml' {
        Push-Location -LiteralPath (Split-Path -Parent $script:Manifest)
        try {
            $json = & $script:UtilityPath cargo inventory
            $LASTEXITCODE | Should -Be 0
            $inventory = ($json | Out-String | ConvertFrom-Json)
            $inventory.workspaceManifest | Should -Not -BeNullOrEmpty
        } finally {
            Pop-Location
        }
    }

    It 'centralizes build and regular dependencies without skipping workspace members' {
        $workspace = Join-Path $TestDrive 'build-workspace'
        [IO.Directory]::CreateDirectory($workspace) | Out-Null
        $manifest = Join-Path $workspace 'Cargo.toml'
        $manifestText = @(
            '[package]'
            'name = "build-consumer"'
            'version = "0.1.0"'
            '[workspace]'
            'members = ["helper"]'
            '[dependencies]'
            'helper = { path = "helper", version = "0.1.0" }'
            '[build-dependencies]'
            'build-helper = "1.0.0"'
            'helper = { path = "helper", version = "0.1.0" }'
            '[dev-dependencies]'
            'helper = { path = "helper", version = "0.1.0" }'
            '[target.''cfg(unix)''.build-dependencies]'
            'conditional-helper = "1.0.0"'
        ) -join "`n"
        [IO.File]::WriteAllText($manifest, $manifestText)
        $helper = Join-Path $workspace 'helper'
        [IO.Directory]::CreateDirectory($helper) | Out-Null
        [IO.File]::WriteAllText((Join-Path $helper 'Cargo.toml'), "[package]`nname = 'helper'`n")
        $output = Join-Path $TestDrive 'build-inventory.json'
        & $script:UtilityPath cargo inventory --workspace-manifest $manifest --output-path $output | Out-Null
        $queryJson = & $script:UtilityPath cargo query `
            --inventory-path $output `
            --section crate-deps `
            --offset 0 `
            --limit 100
        $LASTEXITCODE | Should -Be 0
        $page = $queryJson | Out-String | ConvertFrom-Json
        $page.PSObject.Properties.Name | Should -Contain 'items'
        $dependencies = @($page.items)
        $dependencies.Count | Should -Be 5
        $dependencies.name | Should -Contain 'build-helper'
        $dependencies.name | Should -Contain 'conditional-helper'
        $local = @($dependencies | Where-Object name -EQ helper)
        $local.Count | Should -Be 3
        $local.dependencySection | Should -Contain 'dependencies'
        $local.dependencySection | Should -Contain 'build-dependencies'
        $local.dependencySection | Should -Contain 'dev-dependencies'
        $local.sameWorkspace | Should -Not -Contain $false
        $dependencies.package | Should -Contain 'build-consumer'
    }

    It 'preserves query fields and workspace-root classification' {
        $workspace = Join-Path $TestDrive 'field-workspace'
        [IO.Directory]::CreateDirectory($workspace) | Out-Null
        $manifest = Join-Path $workspace 'Cargo.toml'
        [IO.File]::WriteAllText(
            $manifest,
            @(
                '[package]'
                'name = "service"'
                '[workspace]'
                'members = []'
                '[workspace.dependencies]'
                'explicit = { version = "1.0.0", default-features = false }'
                'unspecified = "1.0.0"'
                '[dependencies]'
                'service-local = { path = ".", default-features = false }'
            ) -join "`n"
        )
        $output = Join-Path $TestDrive 'field-inventory.json'
        & $script:UtilityPath cargo inventory `
            --workspace-manifest $manifest `
            --output-path $output | Out-Null

        $workspacePage = & $script:UtilityPath cargo query `
            --inventory-path $output `
            --section workspace-deps |
            Out-String | ConvertFrom-Json
        $explicit = @($workspacePage.items | Where-Object name -EQ explicit)[0]
        $unspecified = @($workspacePage.items | Where-Object name -EQ unspecified)[0]
        $explicit.defaultFeatures | Should -BeFalse
        $explicit.PSObject.Properties.Name | Should -Contain 'sameWorkspace'
        $explicit.style | Should -BeExactly 'inline-table'
        $unspecified.defaultFeatures | Should -BeNullOrEmpty

        $cratePage = & $script:UtilityPath cargo query `
            --inventory-path $output `
            --section crate-deps |
            Out-String | ConvertFrom-Json
        $row = @($cratePage.items | Where-Object name -EQ service-local)[0]
        $row.package | Should -BeExactly 'service'
        $row.defaultFeatures | Should -BeFalse
        $row.sameWorkspace | Should -BeTrue
    }

    It 'spills a cargo query page when one dependency row exceeds the inline budget' {
        $workspace = Join-Path $TestDrive 'large-row-workspace'
        [IO.Directory]::CreateDirectory($workspace) | Out-Null
        $manifest = Join-Path $workspace 'Cargo.toml'
        $largeFeature = 'feature-' + ('x' * 32768)
        [IO.File]::WriteAllText(
            $manifest,
            "[package]`nname = 'large-row'`n[dependencies]`nhuge = { version = '1', features = ['$largeFeature'] }`n"
        )
        $inventory = Join-Path $TestDrive 'large-row-inventory.json'
        & $script:UtilityPath cargo inventory `
            --workspace-manifest $manifest `
            --output-path $inventory | Out-Null
        $spill = Join-Path $TestDrive 'cargo-query-spill'
        $json = & $script:UtilityPath cargo query `
            --inventory-path $inventory `
            --section crate-deps `
            --spill-dir $spill
        $LASTEXITCODE | Should -Be 0
        $descriptor = $json | Out-String | ConvertFrom-Json
        $descriptor.delivery | Should -BeExactly 'file'
        [long]$descriptor.maxLineBytes | Should -BeGreaterThan 16384
        Test-Path -LiteralPath $descriptor.path -PathType Leaf | Should -BeTrue
    }

    It 'returns failure and writes diagnostics to stderr for a missing manifest' {
        $missing = Join-Path $TestDrive 'missing\Cargo.toml'
        $stderrPath = Join-Path $TestDrive 'inventory.stderr.txt'
        $previousNativeErrorPreference = $PSNativeCommandUseErrorActionPreference
        try {
            $PSNativeCommandUseErrorActionPreference = $false
            $stdout = & $script:UtilityPath cargo inventory --workspace-manifest $missing 2>$stderrPath
            $exitCode = $LASTEXITCODE
        } finally {
            $PSNativeCommandUseErrorActionPreference = $previousNativeErrorPreference
        }
        $exitCode | Should -Not -Be 0
        $stderr = Get-Content -LiteralPath $stderrPath -Raw
        $stderr.Length | Should -BeGreaterThan 0
        ($stdout | Out-String).Length | Should -Be 0
    }
}
