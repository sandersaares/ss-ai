# Development

This document covers how to develop and test the skills in this repo. For end-user usage, see [README.md](README.md). For agent-facing conventions (skill layout, Waza usage, repo idioms), see [AGENTS.md](AGENTS.md).

## Development prerequisites

Required regardless of which area you work in:

- PowerShell (`pwsh`) 7.6 or later, targeting the 7.6 release line.
- Git.
- Rustup and the repository-pinned Rust toolchain, including Clippy/rustfmt.
  Run Cargo from this checkout's root. Windows requires Visual Studio C++
  Build Tools and Windows SDK; Ubuntu requires native compiler/linker tools
  for mimalloc. Evaluation manifest fixtures are not workspace members.
- [`just`](https://github.com/casey/just) command runner. The repo's
  `justfile` supplies shortcuts; `scripts/Invoke-Tests.ps1` is the canonical
  test runner and works without `just`.
  Installs via `cargo` once the Rust toolchain above is in place:

  ```powershell
  cargo install just --locked
  ```

Required for skill-helper unit tests:

- [Pester](https://pester.dev/) 5.x, at least 5.5.0. The runner deliberately
  selects version 5 even when a newer major version is installed:

  ```powershell
  Install-Module Pester -Scope CurrentUser -RequiredVersion 5.7.1 -Force
  ```

Required for eval tooling that reads/writes YAML (e.g. the
`Generate-FoloFullTask.ps1` task generator):

- [`powershell-yaml`](https://github.com/cloudbase/powershell-yaml) 0.4.12 or newer:

  ```powershell
  Install-Module powershell-yaml -Scope CurrentUser -MinimumVersion 0.4.12 -Force
  ```

  This is a *development-only* dependency; end users of the skills do
  not need it. Skill helper scripts (`skills/**/*.ps1`) intentionally
  avoid taking any module dependencies so they can run on a clean
  PowerShell 7 install.

# Testing

Some skills ship with executable helper scripts that have their own unit tests. Tests live under `tests/<skill-name>/` (parallel to `skills/`) and use [Pester](https://pester.dev/) 5.x.

## Test fixture isolation

Treat the checkout as read-only during tests. Immutable fixtures may live in the
repository, but each test must copy any fixture it changes into an isolated
directory created by the operating system's temporary-directory API. The
fixture owner must retain that directory handle until cleanup and avoid shared
names based only on a process ID.

This separation keeps journals, snapshots, staging files, and other rapidly
created or replaced records away from Git tooling, editors, Copilot, search
indexers, security products, and other host processes that watch checkout
directories. Filesystem interference there can make a test fail without
exercising a product defect. It also prevents one test or a second test
invocation from inheriting another invocation's mutable state.

Test concurrency with retained handles, explicit barriers, controlled child
processes, and injected synchronization. Do not depend on real-time sleeps,
host watcher activity, test order, or reduced runner parallelism. A test that
needs to verify sharing or replacement behavior must create the exact competing
handle or lock in its own fixture and release it through controlled test logic.
Do not broaden production retry policy to hide an environmental failure.

## Native component boundaries

The installed `ss-ai` executable composes focused workspace packages.
The [implementation ownership map](packages/ss-ai/docs/implementation.md)
defines their dependency direction. Keep new domain logic in its owning
component rather than adding it to the executable or a general-purpose helper
crate.

Cargo inventory parsing and workspace discovery live in `ss-ai-cargo`,
independently of review services and authentication. Its unit tests cover
in-process parsing; integration tests cover filesystem behavior. The executable
package owns command-line tests, while the workflow and native component
contracts live in Rust integration tests under `packages/*/tests/`.
Pester covers PowerShell scripts, grader behavior, schemas exercised with
runtime-generated records, and the cross-language PowerShell/native boundary
in `tests/SsReviewPowerShellInterop.Tests.ps1`.
Targeted component builds need only that component's dependency graph. Building
the complete executable still builds all of its components; crate separation
does not eliminate cold-build or final-link costs.

## Running tests

Run from the active checkout root. `just --list` lists shortcuts.
The runner supports `-Suite All|Pester|Rust`, `-Path`, and `-FullNameFilter`.
Just test recipes accept array options (`-Path`, `-FullNameFilter`, `-RustTest`)
as consecutive arguments, for example `just test-rust -RustTest native git`.
`-RustTest native,git` also selects both targets. Quote each path or filter that
contains spaces; commas in paths and filters remain literal. Direct PowerShell
runner calls use PowerShell arrays, for example `-RustTest native,git`.
An explicit Pester path does not run Rust checks, but builds the local
native utility when selected PowerShell scripts, graders, or interop suites
invoke it. The runner never uses
the user's installed utility as the test prerequisite. With
`-FullNameFilter`, the runner discovers matching runnable tests before
building native prerequisites. The runner does not build `--no-run`
concurrency helpers for Pester. All Cargo builds
(Pester prerequisites, Clippy, and Rust tests) share the standard Cargo
`target/` directory. It propagates failure status; `All` retains Rust
failures after Pester completes.

Rust checks report separate Clippy and test elapsed times and stream Cargo
output directly to the console. Integration tests that need the standalone
provider fixture (`packages/ss-ai/tests/support/provider.rs`) compile it
once per test binary inside an OS-managed temporary directory, so `cargo test`
works directly without any external preparation step. Installer coverage
lives in `tests/NativeInstallation.Tests.ps1`: simulated Cargo responses exercise
our arguments, errors and artifact parsing, while isolated fixture launchers
exercise PATH discovery and executable identity. These tests use the existing
PowerShell executable; they never compile or install a utility. Cargo owns
compilation, replacement and source-rebuild behavior.

CI rejects Rust compiler and rustdoc warnings in every test job, including
direct compilation of the native provider fixture and the default-feature
release installation. Local builds retain normal warning behavior; set
`CARGO_ENCODED_RUSTFLAGS=-Dwarnings`,
`RUSTDOCFLAGS=-Dwarnings`, and `SS_AI_DENY_RUST_WARNINGS=1` to apply the
same checks locally.

Run every test in the repo:

```powershell
just test
just test-all
just test-rust
```

Filter Rust integration test targets or test names:

```powershell
just test-rust -RustTest native -RustFilter provider
```

Run tests for a single skill:

```powershell
just test-skill ss-cargo-deps-tidy
pwsh -NoProfile -File ./scripts/Invoke-Tests.ps1 -Path ./tests/AgentInstallation.Tests.ps1
```

Filter by `Describe` or `It` name:

```powershell
just test -FullNameFilter '*Get-SectionInfo*'
just test-skill ss-cargo-deps-tidy -FullNameFilter '*Get-SectionInfo*'
```

# Evaluations

## Synthetic reapproval checkpoint evaluation

The `ss-ai-assessment` example `synthetic_assessment` drives the production
evidence, note, aggregation, and completion methods without provider access.
It cannot publish approvals or notices. Its fixture schema contains `files`
(path to an `old`/`new` text pair) and a complete compact `discussion` object.
It accepts no expected-outcome fields. Native source reconstruction and
assessment validation run at both input and persisted-state boundaries.
The driver records delivered text characters, serialized response bytes, and
response counts, including replay. It does not measure model tokens or prove
that a worker understood the evidence.

Build and initialize a synthetic state from the active checkout:

```powershell
#Requires -Version 7.6
Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $true

$artifacts = cargo build -p ss-ai-assessment --example synthetic_assessment --message-format=json |
    ForEach-Object { $_ | ConvertFrom-Json }
$executable = $artifacts |
    Where-Object { $_.reason -eq 'compiler-artifact' -and $_.target.name -eq 'synthetic_assessment' } |
    Select-Object -ExpandProperty executable
& $executable --operation init --state-path "{{STATE}}" --fixture-path "{{FIXTURE}}" --policy-path "{{POLICY}}"
& $executable --operation assessment --state-path "{{STATE}}" --after 0 --limit 10
```

| Placeholder | Value |
| --- | --- |
| `STATE` | New absolute path for this synthetic arm's state. |
| `FIXTURE` | Absolute path to synthetic source/discussion input without expected answers. |
| `POLICY` | Absolute path to this checkout's `skills/ss-autoreapprove/significance.md`. |

Use the returned references with the driver's named `--operation read`, `units`,
`note`, `judge`, `checks`, `resolve`, `checkpoint`, `complete`, and `results`
operations. Their assessment arguments match the skill's native recipes; the
driver replaces provider/run selection with its isolated `--state-path`.
Before recording each unit note, both arms read the complete unit and its
`bindingReference`, including every page. Bindings group related fragments by
digest; the original evidence contains their exact identities and locations.
Workers reacquire the related fragments needed to understand each observation.
State writes use retained sibling locks and atomic replacement. Do not edit
the state JSON to bypass a missing read, stale dependency, or semantic obligation.

Model execution requires explicit authorization. A bounded paired evaluation
uses the same policy and synthetic inputs in both arms. The full-evidence arm
reads every captured side and discussion body. The checkpointed arm uses
separate fresh unit-note, aggregation, and cumulative workers with the skill's
configured model, reasoning, and regular context. Keep expected outcomes and
other arms' answers out of assessor inputs. Compare retained objections,
cross-file interactions, historical context, untrusted discussion handling,
and an equivalent-refactor qualifying control, not outcome labels alone.
This driver exercises assessment semantics, not provider capture or the
public command parser; the native reapproval integration suite covers those
boundaries. Small synthetic cases do not establish summary equivalence for
arbitrary large PRs.

Skills are evaluated end-to-end with [Waza](https://microsoft.github.io/waza/).
Eval specs live under `evals/<skill-name>/<lane>.eval.yaml` (one file per
cost lane, e.g. `trigger.eval.yaml`, `workflow.eval.yaml`) with task
files
under `evals/<skill-name>/tasks/**/*.yaml`.

## Prerequisites

- Waza CLI v0.42.6 or later. Install an official release from
  [microsoft/waza releases](https://github.com/microsoft/waza/releases), or
  check out a compatible release from [microsoft/waza](https://github.com/microsoft/waza)
  and follow its source-build instructions. Custom-agent end-to-end evals use
  `config.agent_directories`, which older Waza versions do not support.
- Always invoke `waza run` from the repo root so relative paths in eval
  specs resolve correctly.
- `waza preflight <spec>` inspects configuration and task discovery offline;
  it does not run hooks, graders, or models. Model execution requires
  explicit authorization. Confirm model availability and supply `--model`
  for an authorized run rather than assuming a configured model remains available.
- `dev/ss-cargo-deps-tidy/evals/Generate-FoloFullTask.ps1` prepares the
  pinned Folo fixture and generated task. Run preparation in a disposable
  checkout when checking it independently; it downloads public source.

## Running an eval

Eval specs are split per cost tier so the cheap lane doesn't pay for
expensive `before_run` hooks. A skill exposes one spec file per lane
under `evals/<skill-name>/<lane>.eval.yaml` (e.g. `trigger.eval.yaml`,
`workflow.eval.yaml`).

Root-level skill orchestration eval specs use `gpt-6.1-terra`, the default skill
orchestrator model. Coordinator runs use long context when the installed Waza or
Copilot SDK exposes that option, matching real review and autoreapproval usage.
Assessment and review worker specs use the model configured for those workers.
`evals/ss-autoreapprove/workers.eval.yaml` uses `gpt-6.2-sol`;
`evals/ss-review/workers.eval.yaml` uses the `gpt-6.1-terra` coordinator.
Managed review tasks retain the model declared by `ss-review-worker`,
`ss-review-prep`, or `ss-review-writeup`. Standard evals must pass on the first
attempt without retries or ad-hoc fixes; reserve retry behavior for dedicated
recovery tasks.

Ordinary eval commands are `just` recipes that wrap `waza run` and write
results to `./eval-results`; dedicated heavy runners keep their results with
their private build state. Any extra arguments you pass after the
recipe name are forwarded verbatim to direct `waza run` invocations, so every `waza run`
flag (`--model`, `--tags`, `--task`, etc.) works without editing the
`justfile`. Run `just --list` to enumerate recipes.

Run every task across every skill and every lane:

```powershell
just eval-all
```

Run trigger evals across every skill, or run every non-trigger, non-`heavy`
`*.eval.yaml` spec across every skill:

```powershell
just eval-triggers
just eval-workflows
```

`just eval-all` runs every `.eval.yaml` spec, including specialized and `heavy`
lanes. It routes the self-review and focus-area-cache `heavy` specs through
their dedicated setup recipes, which establish the checkout, isolated target
and cache directories, checkout-built `ss-ai` executable, and instruction or
provider fixtures required by each evaluator. A tag filter that excludes
`workflow` and `heavy` skips those paid setup paths. Extra `waza run` arguments
go to the ordinary specs; the selected heavy recipes run their fixed task and
model after preparing their specialized environment. The individual opt-in
recipes remain available when running one heavy lane directly.

`eval-workflows` excludes the named `heavy` end-to-end specs. Filter the
selected non-heavy lanes further by tag:

```powershell
just eval-workflows --tags workflow
```

Override the model used by the agent:

```powershell
#Requires -Version 7.6
Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $true

just eval-triggers --model gpt-6.1-terra
```

Run a single spec file (the escape hatch when you want one skill + one
lane, or to target a single task id):

```powershell
just eval evals/ss-cargo-deps-tidy/trigger.eval.yaml
just eval evals/ss-cargo-deps-tidy/trigger.eval.yaml --task trigger-negative-unrelated
```

## Mandatory local pre-PR evals

CI runs the deterministic suites but does not receive agent credits for paid
model evals. Before opening or finalizing a pull request, run the relevant
trigger spec and every affected non-`heavy` workflow or worker spec locally:

```powershell
#Requires -Version 7.6
Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $true

just eval evals/<skill>/trigger.eval.yaml --tags trigger
just eval evals/<skill>/workflow.eval.yaml --tags workflow
just eval evals/<skill>/workers.eval.yaml --tags workflow
just eval evals/ss-review/worker-boundary.eval.yaml --tags workflow
```

Omit a spec that the affected skill does not provide. When a change affects the
shared coordinator contract, run the corresponding trigger spec plus every
affected workflow and worker spec for both `ss-review` and `ss-autoreapprove`.
Use `gpt-6.1-terra` for coordinator runs and select long context through the
installed Waza or Copilot SDK option when available. Do not replace a local
stage eval with a `heavy` lane merely to avoid composing its pre-seeded fixture.

The direct Waza form is equivalent and makes the requested model and output
directory explicit:

```powershell
#Requires -Version 7.6
Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $true

waza run evals/ss-review/workflow.eval.yaml --tags workflow --model gpt-6.1-terra --output-dir .\eval-results
waza run evals/ss-review/workers.eval.yaml --tags workflow --model gpt-6.1-terra --output-dir .\eval-results
waza run evals/ss-review/worker-boundary.eval.yaml --tags workflow --model gpt-6.1-terra --output-dir .\eval-results
waza run evals/ss-autoreapprove/trigger.eval.yaml --tags trigger --model gpt-6.1-terra --output-dir .\eval-results
waza run evals/ss-autoreapprove/workflow.eval.yaml --tags workflow --model gpt-6.1-terra --output-dir .\eval-results
waza run evals/ss-autoreapprove/workers.eval.yaml --tags workflow --model gpt-6.2-sol --output-dir .\eval-results
```

The `ss-autoreapprove` focus-area cache evaluation is opt-in because it runs a
paid end-to-end cold preparation and warm reuse sequence. The dedicated runner
for `focus-area-cache-e2e.eval.yaml` builds the checkout utility, installs fail-closed
local provider shims, and isolates the evaluator-owned instruction directory
without changing the caller's shell environment:

```powershell
& .\dev\ss-autoreapprove\Invoke-AutoreapproveEvaluation.ps1 `
  -Model 'gpt-6.1-terra' `
  -OutputDirectory (Join-Path ([IO.Path]::GetTempPath()) 'ss-autoreapprove-e2e-results') `
  -KeepWorkspace
```

The initial task timeout is intentionally uncalibrated. Treat a timeout as an
incomplete pilot, retain the workspace, and adjust the limit only after a
representative authorized run.

## Tag reference

Eval task tags are kept deliberately small and orthogonal so CI and ad
hoc runs can target the right cost tier without ambiguity. Every task
that is run end-to-end **must** carry exactly one of `trigger` or
`workflow`; `heavy` is added on top when applicable.

| Tag | Meaning | When to apply |
| --- | --- | --- |
| `trigger` | The task scores skill activation/non-activation against a prompt. Inexpensive - exercises the heuristic, not the full workflow. | All tasks under `tasks/trigger/`. |
| `workflow` | The task actually exercises the skill workflow against a fixture (file mutations, validators, etc.). | Any task that asserts on outputs the skill produces. |
| `heavy` | The task is expensive (large fixtures, long timeouts, or high premium-request burn) and should not run on every PR. | Add alongside `workflow` when the cost warrants gating. |

Avoid inventing additional tags. Per-skill or per-fixture distinctions
(e.g. "folo", "cargo-only") belong in the task `id` and `name`, not in
tags - tags are a CI/cost selector, not a categorisation system.

Evaluation coverage is cheap by construction. Use `trials_per_task: 1`,
`parallel: true`, focused fixtures, and stage-specific timeouts. Decompose
workflows into bounded instruction modules and subagents with explicit,
immutable file-backed handoffs, then pre-seed each stage eval from its preceding
stage's validated artifact. This keeps behavioral coverage in fast
non-`heavy` specs. A `heavy` task is reserved for rare cross-stage integration
smoke coverage and must never be the only coverage for an individual stage.

Worker and stage task prompts are blinded evaluation inputs. Do not include
case or finding identifiers, expected verdicts, accept/reject lists, verdict
counts, or pre-authored answer JSON. The worker must derive decisions from the
immutable native inputs, while the grader alone owns the ground-truth mapping.

CI uses [tests.yml](.github/workflows/tests.yml) on Ubuntu for the full Pester
suite, native Clippy and Cargo tests, and release installation validation.
Pull requests have no narrow path filter that could skip installer-only changes.
CI does not run paid model evaluations; the documented Waza recipes are explicit
local entry points.
CI retries Pester package download failures with bounded delays; other
installation errors and persistent download failures fail the job.

### Practical `ss-review` evaluations

The `ss-review` trigger lane contains positive explicit-skill and authorized
handoff cases plus negative generic review and coding cases. Trigger tasks use
`skill_invocation` graders and do not inject the skill body. The workflow and
worker lanes provide real-binary, componentized coverage for source preparation,
focus-area generation and cache reuse, filtering, detection, finding writeup,
deduplication, synthesis, policy classification, publication recovery, and
delivery. Every task creates native `ss-ai` state inside its isolated Waza
workspace. Reviewer subject PowerShell files may live under `fixture/subject/`;
fixture automation and simulation scripts are prohibited.

Run a selected task with the development runner to avoid preparing focus areas
from personal instruction roots:

```powershell
#Requires -Version 7.6
Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $true

& .\dev\ss-review\Invoke-ReviewEvaluation.ps1 `
    -WorkflowSpec 'evals\ss-review\workers.eval.yaml' `
    -Task 'judgment-boundaries' `
    -Model 'gpt-6.1-terra' `
    -OutputDirectory (Join-Path ([IO.Path]::GetTempPath()) 'ss-review-eval-results')
```

The runner removes `COPILOT_CUSTOM_INSTRUCTIONS_DIRS` from the Waza child
process. To exercise instruction discovery, pass `-InstructionDirectory`
with a test-owned directory under the operating system temporary directory or
the `evals/ss-review/fixtures` directory. Run each configuration separately.
This controls the review's explicit instruction roots, not other configuration
or instructions that Waza or the Copilot SDK may load. It does not sandbox
the agent or prove that remote side effects are impossible.

For a fixed instruction source, select
`evals/ss-review/fixtures/instruction-sources`. The instruction-source test
exercises discovery and snapshotting without a model; this does not evaluate
model-driven focus-area preparation.

Focused tasks exercise only their stated stages; they do not prove that a
complete self-review can execute. A full workflow also depends on the runtime's
required nested task capabilities and may create many workers even without
external instructions. Compare runs using the same model, source snapshots and
instruction roots, and inspect both finding quality and execution costs.
Separate cold preparation from cache hits and agent execution from human
waiting time. Native coverage measurements do not predict model-review time.

The opt-in `evals/ss-review/full-self-review.eval.yaml` attempts a complete local
self-review against a small fixture with the complete ordinary built-in
guidance set. It uses the existing authenticated environment, a checkout-built
utility and a temporary focus-area cache, and follows the self-review rule
against remote writes. Run it with `just eval-self-review-full`.

The separate opt-in `evals/ss-review/one-focus-self-review.eval.yaml` evaluates the
same end-to-end workflow with a task-specific skill copy whose
`focus-areas.md` contains only one reference-free evaluator criterion. It keeps
the source, coverage, classification, planted-finding, clean-control and
delivery assertions. Native artifacts must show exactly one reviewer covering
the two fixture files. This is a practical **reduced-guidance workflow**
evaluation: it does not test full guidance coverage or the ordinary skill's
multiple-focus-area behavior. The grader requires every command and preparation
step to use the staged skill root and verifies that the native instruction
snapshot contains the staged criterion. Run it with
`just eval-self-review-one-focus`.

`evals/ss-review/hello-robots-self-review.eval.yaml` is a smaller all-phase
workflow check with an isolated staged skill, one synthetic user-instruction
file and one JavaScript sample. The instruction says that the sample should use
`hello robots` instead of `hello world`. Its dedicated recipe copies only that
instruction into an isolated temporary directory, so
`COPILOT_CUSTOM_INSTRUCTIONS_DIRS` cannot select personal or repository
instructions:

```powershell
just eval-self-review-hello-robots
```

These custom-agent end-to-end evals require Waza v0.42.6 or later for
`config.agent_directories`. The opt-in recipes retain the temporary build,
cache, staged skill, instruction copy, Waza workspace and results for
inspection and re-grading.

For repeated one-focus trials, set `SS_REVIEW_ONE_FOCUS_CACHE_DIR` to an
explicit caller-owned directory under the operating system temporary directory.
Keep that directory across matching runs while giving each trial a new staged
skill root. A newly created cache is cold on its first matching trial: native
restoration reports a miss, and the ordinary generation, publication and save
workflow must populate it. A later trial with the same content, recipe,
generator profile and native build can restore and validate the matching native
entry. A hit is possible, not guaranteed; input changes, freshness, invalid
state or other identity changes can produce another cold preparation. Preserve
cache diagnostics and never create or edit `focus-area-map.json` or cache
records to manufacture a hit.
This override applies only to the evaluation and prevents selection of the
normal user cache.

Neither lane's Waza trial count or task timeout is a hard cap on total task
time, descendant workers, or AI spending. Reusing focus preparation does not
bound total model spending because review, synthesis, classification and
delivery can still invoke models. Apply external limits when required. Use
`-KeepWorkspace` to preserve the task workspace for re-grading without another
model run; remove the retained workspace when it is no longer needed. The caller
also owns the shared one-focus cache directory and must remove it after the
comparison, including after an incomplete or failed run.
The setup and limits are in
`Get-Help .\dev\ss-review\evals\Grade-E2eSelfReview.ps1 -Examples`. A capability
failure or incomplete attempt is not a successful evaluation.

The workspace [Cargo.toml](Cargo.toml) sets `debug = "line-tables-only"` for
`[profile.dev]` (inherited by `[profile.test]`) and `[profile.release]`, keeping
backtrace source locations without full debug information in both local and CI
builds. Set `CARGO_PROFILE_DEV_DEBUG=full` when full debugger symbols are needed
locally. The workflow sets `CARGO_INCREMENTAL: "0"` at the top level so
disposable runners avoid unused incremental state across all jobs, while local
developer builds retain Cargo's default incremental compilation.

Installation tests use test-owned homes and isolated fixture launchers with
simulated Cargo results. Never run the real installer against the developer's profile as a test.
Provider fixtures are sanitized; tests must not contact live review services.
Report dependency setup is opt-in and documented in the skill's platform guide.

## Authoring eval specs

See [AGENTS.md](AGENTS.md) for the Waza grader and task YAML
conventions (path resolution, fixture layout, grader nesting). The
upstream guides are also required reading:

- <https://microsoft.github.io/waza/guides/eval-yaml/>
- <https://microsoft.github.io/waza/guides/graders/>
- <https://microsoft.github.io/waza/reference/schema/>
- <https://microsoft.github.io/waza/reference/cli/>
