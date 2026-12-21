# Recipes use PowerShell syntax on every supported platform.
# CommandWithArgs preserves positional recipe arguments as data, not PowerShell source.
set shell := ["pwsh", "-NoLogo", "-NoProfile", "-NonInteractive", "-CommandWithArgs"]
set windows-shell := ["pwsh.exe", "-NoLogo", "-NoProfile", "-NonInteractive", "-CommandWithArgs"]
set script-interpreter := ["pwsh"]

# List available recipes.
_default:
    @just --list

# Regenerate canonical JSON Schemas from native workflow contracts.
generate-schemas:
    cargo run --quiet --package ss-ai --features schema-generator --bin ss-ai-generate-schemas

# Run every Pester test through the canonical runner.
#   just test
#   just test -FullNameFilter '*Get-SectionInfo*'
# Reconstruct named options and arrays from argv before invoking the runner.
[positional-arguments]
test *ARGS:
    Set-StrictMode -Version Latest; $ErrorActionPreference = 'Stop'; $PSNativeCommandUseErrorActionPreference = $true; \
    $forwarded = @($args | Select-Object -Skip 1); \
    . ./scripts/lib/TestRecipeArguments.ps1; \
    $parameters = ConvertFrom-TestRecipeArguments -ArgumentList (@('-Suite', 'Pester') + $forwarded); \
    & ./scripts/Invoke-Tests.ps1 @parameters; \
    exit $LASTEXITCODE

# Run Pester tests for one skill.
#   just test-skill ss-cargo-deps-tidy
#   just test-skill ss-cargo-deps-tidy -FullNameFilter '*Get-SectionInfo*'
[positional-arguments]
test-skill SKILL *ARGS:
    Set-StrictMode -Version Latest; $ErrorActionPreference = 'Stop'; $PSNativeCommandUseErrorActionPreference = $true; \
    $forwarded = @($args | Select-Object -Skip 2); \
    . ./scripts/lib/TestRecipeArguments.ps1; \
    $parameters = ConvertFrom-TestRecipeArguments -ArgumentList (@('-Path', "./tests/$($args[1])/") + $forwarded); \
    & ./scripts/Invoke-Tests.ps1 @parameters; \
    exit $LASTEXITCODE

# Run native Clippy and Cargo tests without Pester.
[positional-arguments]
test-rust *ARGS:
    Set-StrictMode -Version Latest; $ErrorActionPreference = 'Stop'; $PSNativeCommandUseErrorActionPreference = $true; \
    $forwarded = @($args | Select-Object -Skip 1); \
    . ./scripts/lib/TestRecipeArguments.ps1; \
    $parameters = ConvertFrom-TestRecipeArguments -ArgumentList (@('-Suite', 'Rust') + $forwarded); \
    & ./scripts/Invoke-Tests.ps1 @parameters; \
    exit $LASTEXITCODE

# Run all Pester and native checks.
[positional-arguments]
test-all *ARGS:
    Set-StrictMode -Version Latest; $ErrorActionPreference = 'Stop'; $PSNativeCommandUseErrorActionPreference = $true; \
    $forwarded = @($args | Select-Object -Skip 1); \
    . ./scripts/lib/TestRecipeArguments.ps1; \
    $parameters = ConvertFrom-TestRecipeArguments -ArgumentList (@('-Suite', 'All') + $forwarded); \
    & ./scripts/Invoke-Tests.ps1 @parameters; \
    exit $LASTEXITCODE

# Run a single eval spec. Extra args are forwarded to `waza run`.
#   just eval evals/ss-cargo-deps-tidy/trigger.eval.yaml
#   just eval evals/ss-cargo-deps-tidy/trigger.eval.yaml --task trigger-negative-unrelated
eval SPEC *ARGS:
    waza run {{SPEC}} --output-dir ./eval-results {{ARGS}}

# Run every skill's trigger-lane eval. Extra args are forwarded to `waza run`.
#   just eval-triggers
#   just eval-triggers --model gpt-6.2-sol --tags trigger
eval-triggers *ARGS:
    Get-ChildItem evals/*/trigger.eval.yaml | ForEach-Object { waza run $_.FullName --output-dir ./eval-results {{ARGS}}; if ($LASTEXITCODE -ne 0) { throw "Waza failed: $($_.FullName)" } }

# Run every skill's non-heavy workflow and worker eval. Extra args are forwarded to `waza run`.
#   just eval-workflows
#   just eval-workflows --tags workflow
eval-workflows *ARGS:
    $heavySpecs = @('full-self-review.eval.yaml', 'one-focus-self-review.eval.yaml', 'hello-robots-self-review.eval.yaml', 'focus-area-cache-e2e.eval.yaml'); \
    Get-ChildItem evals/*/*.eval.yaml | Where-Object { $_.Name -ne 'trigger.eval.yaml' -and $_.Name -notin $heavySpecs } | ForEach-Object { waza run $_.FullName --output-dir ./eval-results {{ARGS}}; if ($LASTEXITCODE -ne 0) { throw "Waza failed: $($_.FullName)" } }

# Run the opt-in full self-review evaluation in an isolated checkout build.
eval-self-review-full:
    Set-StrictMode -Version Latest; $ErrorActionPreference = 'Stop'; $PSNativeCommandUseErrorActionPreference = $true; \
    $root = Join-Path ([IO.Path]::GetTempPath()) ('ss-review-full-' + [guid]::NewGuid().ToString('N')); \
    [void] [IO.Directory]::CreateDirectory($root); \
    $env:SS_REVIEW_E2E_CHECKOUT = (Get-Location).ProviderPath; $env:CARGO_TARGET_DIR = Join-Path $root 'build'; \
    cargo build --locked --package ss-ai --bin ss-ai; \
    $env:PATH = (Join-Path $env:CARGO_TARGET_DIR 'debug') + [IO.Path]::PathSeparator + $env:PATH; \
    & ./dev/ss-review/Invoke-ReviewEvaluation.ps1 -WorkflowSpec 'evals/ss-review/full-self-review.eval.yaml' -Task 'local-pass-validity' -Model 'gpt-6.1-terra' -OutputDirectory (Join-Path $root 'results') -KeepWorkspace

# Run the opt-in one-focus self-review evaluation with a staged skill and cache.
eval-self-review-one-focus:
    Set-StrictMode -Version Latest; $ErrorActionPreference = 'Stop'; $PSNativeCommandUseErrorActionPreference = $true; \
    $root = Join-Path ([IO.Path]::GetTempPath()) ('ss-review-one-focus-' + [guid]::NewGuid().ToString('N')); \
    [void] [IO.Directory]::CreateDirectory($root); \
    $env:SS_REVIEW_E2E_CHECKOUT = (Get-Location).ProviderPath; $env:CARGO_TARGET_DIR = Join-Path $root 'build'; \
    $env:SS_REVIEW_ONE_FOCUS_SKILL_ROOT = Join-Path $root 'skill'; $env:SS_REVIEW_ONE_FOCUS_CACHE_DIR = Join-Path $root 'cache'; \
    cargo build --locked --package ss-ai --bin ss-ai; \
    $env:PATH = (Join-Path $env:CARGO_TARGET_DIR 'debug') + [IO.Path]::PathSeparator + $env:PATH; \
    & ./dev/ss-review/Invoke-ReviewEvaluation.ps1 -WorkflowSpec 'evals/ss-review/one-focus-self-review.eval.yaml' -Task 'one-focus-local-pass-validity' -Model 'gpt-6.1-terra' -OutputDirectory (Join-Path $root 'results') -KeepWorkspace

# Run the fast opt-in self-review with one staged synthetic user instruction.
eval-self-review-hello-robots:
    Set-StrictMode -Version Latest; $ErrorActionPreference = 'Stop'; $PSNativeCommandUseErrorActionPreference = $true; \
    $root = Join-Path ([IO.Path]::GetTempPath()) ('ss-review-hello-robots-' + [guid]::NewGuid().ToString('N')); \
    [void] [IO.Directory]::CreateDirectory($root); \
    $env:SS_REVIEW_E2E_CHECKOUT = (Get-Location).ProviderPath; $env:CARGO_TARGET_DIR = Join-Path $root 'build'; \
    $env:SS_REVIEW_HELLO_ROBOTS_SKILL_ROOT = Join-Path $root 'skill'; $env:SS_REVIEW_HELLO_ROBOTS_CACHE_DIR = Join-Path $root 'cache'; \
    $env:SS_REVIEW_HELLO_ROBOTS_INSTRUCTION_DIR = Join-Path $root 'instructions'; \
    Copy-Item -LiteralPath ./evals/ss-review/fixtures/e2e/hello-robots/instructions -Destination $env:SS_REVIEW_HELLO_ROBOTS_INSTRUCTION_DIR -Recurse; \
    cargo build --locked --package ss-ai --bin ss-ai; \
    $env:PATH = (Join-Path $env:CARGO_TARGET_DIR 'debug') + [IO.Path]::PathSeparator + $env:PATH; \
    & ./dev/ss-review/Invoke-ReviewEvaluation.ps1 -WorkflowSpec 'evals/ss-review/hello-robots-self-review.eval.yaml' -Task 'hello-robots-self-review' -Model 'gpt-6.1-terra' -OutputDirectory (Join-Path $root 'results') -InstructionDirectory $env:SS_REVIEW_HELLO_ROBOTS_INSTRUCTION_DIR -KeepWorkspace

# Run the opt-in autoreapproval cache evaluation through its isolated provider runner.
eval-autoreapprove-focus-cache:
    Set-StrictMode -Version Latest; $ErrorActionPreference = 'Stop'; $PSNativeCommandUseErrorActionPreference = $true; \
    $root = Join-Path ([IO.Path]::GetTempPath()) ('ss-autoreapprove-focus-cache-' + [guid]::NewGuid().ToString('N')); \
    & ./dev/ss-autoreapprove/Invoke-AutoreapproveEvaluation.ps1 -Model 'gpt-6.1-terra' -OutputDirectory (Join-Path $root 'results') -KeepWorkspace

# Run every eval (both lanes, every skill). Extra args are forwarded to `waza run`.
#   just eval-all
#   just eval-all --tags trigger
[positional-arguments]
eval-all *ARGS:
    $forwarded = @($args | Select-Object -Skip 1); \
    $tagFilter = $null; \
    for ($index = 0; $index -lt $forwarded.Count; $index++) { if ($forwarded[$index] -ceq '--tags' -and $index + 1 -lt $forwarded.Count) { $tagFilter = [string]$forwarded[$index + 1] } elseif ($forwarded[$index] -like '--tags=*') { $tagFilter = ([string]$forwarded[$index]).Substring(7) } }; \
    $heavySelected = [string]::IsNullOrWhiteSpace($tagFilter) -or @($tagFilter -split '[, ]+' | Where-Object { $_ -cin @('workflow', 'heavy') }).Count -gt 0; \
    $heavySpecs = @('full-self-review.eval.yaml', 'one-focus-self-review.eval.yaml', 'hello-robots-self-review.eval.yaml', 'focus-area-cache-e2e.eval.yaml'); \
    Get-ChildItem evals/*/*.eval.yaml | Where-Object { $_.Name -notin $heavySpecs } | ForEach-Object { waza run $_.FullName --output-dir ./eval-results @forwarded; if ($LASTEXITCODE -ne 0) { throw "Waza failed: $($_.FullName)" } }; \
    if ($heavySelected) { \
        just eval-self-review-full; if ($LASTEXITCODE -ne 0) { throw 'Heavy self-review evaluation failed.' }; \
        just eval-self-review-one-focus; if ($LASTEXITCODE -ne 0) { throw 'Heavy one-focus evaluation failed.' }; \
        just eval-self-review-hello-robots; if ($LASTEXITCODE -ne 0) { throw 'Heavy hello-robots evaluation failed.' }; \
        just eval-autoreapprove-focus-cache; if ($LASTEXITCODE -ne 0) { throw 'Heavy focus-area cache evaluation failed.' } \
    }