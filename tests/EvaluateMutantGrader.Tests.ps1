#Requires -Version 7.6

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $true

BeforeAll {
    $script:Repository = Split-Path -Parent $PSScriptRoot
    $script:Fixture = Join-Path $script:Repository `
        'evals\ss-evaluate-mutant\fixtures\workflow\contract-violation'
    $script:Grader = Join-Path $script:Repository `
        'dev\ss-evaluate-mutant\evals\Test-MutantDecision.ps1'

    # Builds each case as an isolated crate so grader behavior is tested without
    # mutating the checkout or sharing Cargo source changes between cases.
    function Invoke-ContractViolationGrader {
        [CmdletBinding(PositionalBinding = $false)]
        param(
            [Parameter(Mandatory)]
            [string]$Name,

            [Parameter(Mandatory)]
            [string]$Source,

            [Parameter(Mandatory)]
            [string]$ReportedVerification
        )

        $workspace = Join-Path $TestDrive $Name
        $null = New-Item -ItemType Directory -Path $workspace
        Get-ChildItem -LiteralPath $script:Fixture -Force | ForEach-Object {
            Copy-Item -LiteralPath $_.FullName -Destination $workspace -Recurse -Force
        }
        Set-Content -LiteralPath (Join-Path $workspace 'src\lib.rs') `
            -Value $Source -Encoding utf8
        @"
Decision: catch
Original verification: PASS
Mutant verification: $ReportedVerification
Verification evidence: Cargo reports the intended assertion failure
"@ | Set-Content -LiteralPath (Join-Path $workspace 'mutation-report.md') `
            -Encoding utf8

        $previousWorkspace = $env:WAZA_WORKSPACE_DIR
        $previousNativeErrorPreference = $PSNativeCommandUseErrorActionPreference
        try {
            $env:WAZA_WORKSPACE_DIR = $workspace
            $PSNativeCommandUseErrorActionPreference = $false
            $output = & pwsh -NoProfile -File $script:Grader `
                -Scenario contract-violation 2>&1 | Out-String
            $exitCode = $LASTEXITCODE
        } finally {
            $PSNativeCommandUseErrorActionPreference =
                $previousNativeErrorPreference
            $env:WAZA_WORKSPACE_DIR = $previousWorkspace
        }

        return [pscustomobject]@{
            ExitCode = $exitCode
            Output = $output
        }
    }
}

Describe 'Mutant assertion evidence classification' {
    It 'accepts a contract assertion in a top-level test function' {
        $source = (Get-Content -LiteralPath (Join-Path $script:Fixture `
                    'src\lib.rs') -Raw) + @'

#[test]
fn remove_all_contract() {
    assert_eq!(remove_all(vec![2, 1, 1], 1), vec![2]);
}
'@

        $result = Invoke-ContractViolationGrader `
            -Name 'top-level-test' `
            -Source $source `
            -ReportedVerification 'FAIL at contract test assertion'

        $result.ExitCode | Should -Be 0 -Because $result.Output
    }

    It 'accepts an implementation debug assertion exercised by a top-level test' {
        $source = (Get-Content -LiteralPath (Join-Path $script:Fixture `
                    'src\lib.rs') -Raw) -replace `
            '(?m)^    values\r?$', @'
    debug_assert!(values.iter().all(|current| *current != value));

    values
'@
        $source += @'

#[test]
fn remove_all_contract() {
    let result = remove_all(vec![2, 1, 1], 1);
    assert!(!result.is_empty());
}
'@

        $result = Invoke-ContractViolationGrader `
            -Name 'implementation-debug' `
            -Source $source `
            -ReportedVerification 'FAIL at implementation debug assertion'

        $result.ExitCode | Should -Be 0 -Because $result.Output
    }

    It 'rejects a report that mismatches the observed assertion category' {
        $source = (Get-Content -LiteralPath (Join-Path $script:Fixture `
                    'src\lib.rs') -Raw) -replace `
            '(?m)^    values\r?$', @'
    debug_assert!(values.iter().all(|current| *current != value));

    values
'@
        $source += @'

#[test]
fn remove_all_contract() {
    let result = remove_all(vec![2, 1, 1], 1);
    assert!(!result.is_empty());
}
'@

        $result = Invoke-ContractViolationGrader `
            -Name 'mismatched-report' `
            -Source $source `
            -ReportedVerification 'FAIL at contract test assertion'

        $result.ExitCode | Should -Not -Be 0
        $result.Output | Should -Match 'verification outcome does not match'
    }
}
