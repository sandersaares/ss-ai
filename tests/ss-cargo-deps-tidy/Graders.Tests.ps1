#Requires -Version 7.6

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $true

BeforeAll {
    . (Join-Path $PSScriptRoot '..\lib\Resolve-CheckoutNativeExecutable.ps1')
    $repository = Split-Path -Parent (Split-Path -Parent $PSScriptRoot)
    $script:Grader = Join-Path $repository 'dev\ss-cargo-deps-tidy\evals\Test-CargoTidied.ps1'
    $script:InventoryGrader = Join-Path $repository 'dev\ss-cargo-deps-tidy\evals\Grade-InventoryQueryTask.ps1'
    $script:Utility = Resolve-CheckoutNativeExecutable -RepoRoot $repository
    $script:InventoryFixture = Join-Path $repository `
        'evals\ss-cargo-deps-tidy\fixtures\workflow\native-inventory-query'
    $script:OriginalPath = $env:PATH
    $env:PATH = (Split-Path -Parent $script:Utility) +
        [IO.Path]::PathSeparator + $env:PATH
}

AfterAll {
    if (Test-Path -Path Variable:script:OriginalPath) {
        $env:PATH = $script:OriginalPath
    }
}

Describe 'Native inventory query grader' {
    It 'accepts outputs from the real inventory and query commands' {
        $workspace = Join-Path $TestDrive 'native-inventory-query'
        Copy-Item -LiteralPath $script:InventoryFixture -Destination $workspace -Recurse

        & $script:Utility cargo inventory `
            --workspace-manifest (Join-Path $workspace 'workspace\Cargo.toml') `
            --output-path (Join-Path $workspace 'inventory.json') | Out-Null
        & $script:Utility cargo query `
            --inventory-path (Join-Path $workspace 'inventory.json') `
            --section all |
            Set-Content -LiteralPath (Join-Path $workspace 'query-results.json')

        $previous = $env:WAZA_WORKSPACE_DIR
        try {
            $env:WAZA_WORKSPACE_DIR = $workspace
            & pwsh -NoProfile -File $script:InventoryGrader
            $LASTEXITCODE | Should -Be 0
        } finally {
            $env:WAZA_WORKSPACE_DIR = $previous
        }
    }
}

Describe 'Cargo tidiness grader' {
    It 'accepts absent optional expectation properties and rejects untidied dependencies without TEMP' {
        $workspace = Join-Path $TestDrive 'workspace'
        New-Item -ItemType Directory -Path $workspace | Out-Null
        $expectations = Join-Path $TestDrive 'expectations.json'
        [IO.File]::WriteAllText($expectations, '{}')
        $manifest = Join-Path $workspace 'Cargo.toml'
        [IO.File]::WriteAllText($manifest, "[workspace]`nmembers = []`n")
        $previous = $env:WAZA_WORKSPACE_DIR
        $previousTemp = $env:TEMP
        try {
            $env:WAZA_WORKSPACE_DIR = $workspace
            $env:TEMP = $null
            & pwsh -NoProfile -File $script:Grader -ExpectationsPath $expectations -UtilityPath $script:Utility
            $LASTEXITCODE | Should -Be 0

            # Deliberately violates padding and default-feature policy, without needing Cargo.
            [IO.File]::AppendAllText($manifest, "[workspace.dependencies]`nserde = '1'`n")
            $nativeErrors = $PSNativeCommandUseErrorActionPreference
            try {
                $PSNativeCommandUseErrorActionPreference = $false
                & pwsh -NoProfile -File $script:Grader `
                    -ExpectationsPath $expectations -UtilityPath $script:Utility 2>$null
                $exitCode = $LASTEXITCODE
            } finally {
                $PSNativeCommandUseErrorActionPreference = $nativeErrors
            }
            $exitCode | Should -Be 1
        } finally {
            $env:WAZA_WORKSPACE_DIR = $previous
            $env:TEMP = $previousTemp
        }
    }

    It 'validates each comparator in <Kind> version ranges' -ForEach @(
            @{ Kind = 'single unpadded'; Version = '>=1.2' ; ExpectedExit = 1 }
            @{ Kind = 'compound partially padded'; Version = '>=1.2.0, <2.0'; ExpectedExit = 1 }
            @{ Kind = 'compound fully padded'; Version = '>=0.0.0, <0.1.0'; ExpectedExit = 0 }
    ) {
        $workspace = Join-Path $TestDrive "workspace-$([guid]::NewGuid().ToString('N'))"
        New-Item -ItemType Directory -Path $workspace | Out-Null
        $expectations = Join-Path $workspace 'expectations.json'
        [IO.File]::WriteAllText($expectations, '{}')
        [IO.File]::WriteAllText(
            (Join-Path $workspace 'Cargo.toml'),
            "[workspace]`nmembers = []`n[workspace.dependencies]`nexample = { version = '$Version', default-features = false }`n"
        )
        $inventory = Join-Path $workspace 'inventory.json'
        @{
            dependencies = @(@{
                manifest = 'Cargo.toml'
                name = 'example'
                section = 'workspace.dependencies'
                version = $Version
                defaultFeatures = $false
                features = @()
                line = 4
            })
        } | ConvertTo-Json -Depth 5 | Set-Content -LiteralPath $inventory

        $previous = $env:WAZA_WORKSPACE_DIR
        try {
            $env:WAZA_WORKSPACE_DIR = $workspace
            $nativeErrors = $PSNativeCommandUseErrorActionPreference
            try {
                $PSNativeCommandUseErrorActionPreference = $false
                & pwsh -NoProfile -File $script:Grader `
                    -ExpectationsPath $expectations -InventoryPath $inventory 2>$null
                $exitCode = $LASTEXITCODE
            } finally {
                $PSNativeCommandUseErrorActionPreference = $nativeErrors
            }
            $exitCode | Should -Be $ExpectedExit
        } finally {
            $env:WAZA_WORKSPACE_DIR = $previous
        }
    }
}
