# Agent guide for `ss-ai`

Skills live under `skills/`, native tooling under `packages/`, Waza evaluations under `evals/`, and
Pester tests under `tests/`. Resolve the active checkout root, including
worktrees and paths containing spaces; never assume a user's installation path.

## Version compatibility

Follow the [workflow-state version policy](packages/ss-ai/docs/design.md#version-compatibility).
Do not add or retain cross-version session readers, migrations, or recovery
paths. Read-only recovery is not an exception. Reject incompatible schemas
without changing stored state; use one utility version throughout a session.

Backward compatibility is not a requirement; breaking changes do not require
compatibility shims or migrations.

## Dead code and pruning

The `ss-ai` binary tools, internal crates, schemas, fixtures, templates, and
helper assets exist solely to serve the agent skills in this repository.
Anything not used directly or indirectly by a skill in `skills/`, or by active
tests, eval graders, fixtures, and supporting infrastructure exercising those
live skills, is dead code. Prune dead code aggressively as part of every
commit; never leave unused CLI subcommands, flags, library APIs, templates,
schemas, or fixtures behind.

## PowerShell and script contracts

Target the PowerShell 7.6 release line (`#Requires -Version 7.6`). Every
advanced executable declares `[CmdletBinding(PositionalBinding = $false)]`.
Agent-facing skill scripts accept named arguments only and declare no
explicit parameter positions. Dot-sourced libraries belong under `lib/`.
`tests/LibraryLayout.Tests.ps1` covers root `Install.ps1`, repository scripts,
skill executables, and developer/evaluation tools.

Use root `Install.ps1` for skills and runtime dependencies;
do not introduce a second installation command. Do not configure user-facing
Copilot preferences. `scripts/Invoke-Tests.ps1` is the test entry point.
Keep developer tools off the user PATH.

## Shared access and workflow data

### Outcome boundaries and minimal state

Native code enforces external and structural invariants: pinned Git
comparisons, isolated checkouts, immutable source snapshots, provider
transactions, human authority gates, duplicate-publication prevention, and
final domain coverage. Native code does not prove that an LLM read a passage,
considered an option, or followed an intermediate reasoning step.

- **Reference immutable sources; do not rewrite them.** Index instruction files,
  code, and captures deterministically and pass stable local identifiers. Do
  not materialize a second LLM-authored coordinate system or verify
  line-interval provenance over rewritten text.
- **Separate local worker drafts from shared transactions.** Local analysis
  workers read immutable inputs and write private atomic output files into
  manifest-scoped, non-overlapping paths; only the coordinator aggregates
  completed outputs into a write-once phase artifact. Shared human decision
  journals and external provider transactions retain locks, freshness checks,
  uncertain-write reconciliation, and verified publication receipts.
- **Record actionable outcomes, not negative proofs.** Persist findings,
  merges, explicit scope exclusions, and final judgments. Do not require
  structured logs for unmerged candidates, per-character proof-of-reading
  receipts, or multi-round LLM self-verification ledgers.
- **Keep schemas minimal.** Introduce a persisted schema or field only when a
  deterministic downstream consumer or rendered user artifact requires it.

Assume commands can overlap within one session. Readers permit concurrent
readers and atomic replacement. Publish complete files atomically and hold
retained sibling locks across read-modify-write transactions. Use bounded,
contention-specific retries, never retry unrelated failures, discard updates,
or delete active lock files. Test overlaps with controlled synchronization,
not real-time sleeps.

Tests must treat the checkout as read-only. Put each test's mutable files and
directories in an OS-managed temporary directory with automatic cleanup. Keep
immutable fixture inputs under version control, but copy them before a test
changes them. Checkout-local journals, snapshots, and other rapidly replaced
files can conflict with host watchers and indexers independently of the code
under test. Use explicit handles or controlled filesystem locks for contention
tests instead of relying on checkout activity, process scheduling, or time.

Bash setup acquires its private environment lock before the retained
`$HOME/.config/shell-startup.lock`, and releases them in reverse order.
Any independent startup-file writer must follow the same shared lock convention.

Deterministic machine-readable workflow records have explicit schemas and
maintained writers/readers. Follow
[Validation boundaries](packages/ss-ai/docs/design.md#validation-boundaries).
LLM workflow outputs prefer free-form text. When a structured format is
unavoidable, the next deterministic stage validates the LLM-produced input
once. Deterministic `ss-ai` outputs are parsed directly without extra
validation: deserialize them into strongly typed domain structs rather than
holding unstructured `serde_json::Value` objects and manually validating
fields. Data at the boundary is either structured and parsed into a valid type
or intentionally unstructured, such as opaque pass-through bytes or free-form
LLM input. Never invent serialization tools during skill execution, coerce
malformed records, or silently treat missing input as completed work. Preserve
the review and autoreapproval authority boundaries and human decision gates.

## Context and commands

Load guidance by responsibility and active task. Keep common rules small
and canonical; read specialized procedures only when relevant. Assignment
construction, validation, recovery, and cache inputs share one context
contract. Test required inclusion and irrelevant-document exclusion.
Later review stages improve findings under the same eligibility rules.
Separate finding validity, explanation clarity, and remedy practicality.
Delegated dispatches that reference skill-relative guides, recipes, schemas, or
prompts use the authoritative absolute skill root and absolute paths to those
files, never bare relative filenames. Directly composed prompts also supply the
resolved absolute `ss-ai` executable path when native commands apply; native
assignment-backed prompts remain verbatim because their assignment documents
carry those resolved inputs. Workers treat supplied roots and paths as
authoritative and report missing or unresolvable prerequisites to the
orchestrator instead of searching outside the assigned skill root or workspace,
such as under `~/.copilot` or other session snapshots.

Never require an LLM coordinator or worker to copy large lists, verbatim command
templates, or cross-phase identity or root metadata inline across prompts, or
to recover that data from conversation memory or ad hoc SQL after compaction.
Materialize variable-sized or list-valued inputs as immutable files in session
state and pass only their paths. Runtime dispatch prompts remain constant-size
with respect to the workload. Keep deterministic outputs trusted when parsed,
and validate unavoidable LLM-authored schemas at the next deterministic stage.
Reuse an active skill's typed manifest or snapshot contract instead of
inventing another file format.

Skills discover user-supplied instructions through the comma-separated
`COPILOT_CUSTOM_INSTRUCTIONS_DIRS` environment variable; do not assume a
co-located instruction repository or require personal instruction filenames.
When changing native code, read the package's `AGENTS.md` and applicable
configured instructions. Waza guides are conditional evaluation
context, not prerequisites for native or review-helper work.

## Repository layout

- `skills/<skill-name>/SKILL.md` - skill entry point; runtime commands
  live under `scripts/`, libraries under `scripts/lib/`.
- `dev/<skill-name>/` - development-only commands. Cargo evaluation
  preparation and graders live under `dev/ss-cargo-deps-tidy/evals/`.
- `evals/<skill-name>/`
  - `<lane>.eval.yaml` - one spec per cost lane (e.g.
    `trigger.eval.yaml`, `workflow.eval.yaml`); lanes isolate
    expensive `before_run` hooks.
  - `tasks/**/*.yaml` - individual tasks. Tags are a separate,
    deliberately small vocabulary for CI cost tiers
    ([tag reference](DEVELOPMENT.md#tag-reference)).
  - `fixtures/` - files copied into the per-task workspace (default
    `./fixtures` relative to the eval YAML).
- `tests/<skill-name>/` - Pester tests for skill helpers (see
  [DEVELOPMENT.md](DEVELOPMENT.md)).

## Waza essentials

- Locate current Waza through PATH or an explicitly configured executable
  path. Use `waza --help` / `waza run --help`.
- **Run from the active checkout root.** Several paths (`skill_path`,
  per-task `context_dir`, the `diff` grader's `context_dir`,
  `--context-dir`) resolve against the CWD, not the YAML file - see
  [docs/waza-graders.md](docs/waza-graders.md#paths-are-resolved-against-cwd-not-the-yaml-file).

```powershell
waza run evals/<skill>/<lane>.eval.yaml --tags <tag> --output-dir .\eval-results
```

### Evaluation design principles

Follow the [evaluation design principles](docs/waza-graders.md#evaluation-design-principles):

- Validate explicit structured fields or behavioral outcomes instead of
  matching wording or regex phrases in unstructured prose.
- Verify durable state, persisted artifacts, or evaluator-owned boundary
  receipts instead of parsing shell transcripts for command execution.
- Do not assert specific emitted PowerShell variable names, cmdlet names,
  pipeline shapes, or script syntax.
- Standard evals must pass on the first attempt without retries, coordinator
  coaching through `write_agent` challenges, or ad-hoc fixes to failed runs.
  Test retry and recovery behavior only in dedicated recovery eval tasks.
  Never relax graders to mask a worker rejection or retry.
- Worker evaluations must dispatch the real managed agent profile under its
  declared model. Do not simulate the profile by disabling delegation or by
  substituting an ad-hoc worker configuration.
- Keep task prompts blinded: never expose expected case identifiers, verdict
  counts, accept/reject lists, or pre-authored answer JSON artifacts.

## Workflow contract integrity

Rust structs are the single source of truth for every checked-in JSON Schema.
Run `just generate-schemas` after changing a serialized workflow contract. CI
regenerates the schemas in memory, compares them byte-for-byte with every
checked-in artifact, and runs negative-parity cases through both JSON Schema and
the production Rust parser.

Every skill Markdown `json` fence has a contract boundary immediately before the
fence: `<!-- contract: <schema-path> -->`, a schema `$defs` selector, or
`<!-- contract: non-contract (<reason>) -->`. CI instantiates placeholders,
validates each bound example against the generated schema and production Rust
parser, checks that Markdown and generated-prompt paths exist, parses CLI recipes
with the production `clap` command tree, exercises semantic handler requirements,
and round-trips worker prompts through the real assignment contracts. Do not
weaken these gates with prose matching or test-only parser variants.

Cross-file references to checked-in skill or agent Markdown files use Markdown
links rather than bare inline-code filename tokens. A reference to a specific
rule, policy, or field set includes its `#<heading-slug>` fragment. Each
referenced slug exists exactly once in the target document and its section
contains substantive content before the next heading of equal or higher level.
Every checked-in authority document whose rules a worker phase is instructed to
apply is delivered through that phase's `worker-assignment` document bundle or
dispatch contract. Runtime-generated Markdown files such as `scope.md` are not
checked-in paths under `skills/` or `agents/`, so they remain ordinary inline
path values rather than checked-in authority links.

## Evaluation accuracy and pre-PR execution

CI does not receive paid agent-model credits. Before opening or finalizing a
pull request, contributors and agents run the relevant `trigger` eval and every
affected non-`heavy` `workflow` or `workers` spec locally. Use the active
checkout root and the exact commands in `DEVELOPMENT.md`; an unavailable Waza
prerequisite or rejected paid-model authorization is a reported blocker, not a
reason to reinterpret the eval contract.

Evals match the runtime they exercise. Coordinator workflows use
`gpt-6.1-terra` with long context wherever the installed Waza or Copilot SDK
supports it; worker evaluations use each worker's configured model and context.
Keep tasks cheap enough to run before every pull request: one trial per task,
parallel execution, focused fixtures, short stage timeouts, and no unrelated
provider or build setup.

Standard evals are turn-zero acceptance tests: they must pass without retries,
`write_agent` coaching, or ad-hoc repair of the worker or its output. Dedicated
recovery tasks alone may exercise retry behavior, and no grader change may turn
a rejection or retried run into an accepted result. Worker evals exercise the
managed profile and its declared model rather than a delegation-disabled
simulation.

Decompose workflows into bounded, independently evaluable stage modules or
subagents with explicit immutable file handoffs. Pre-seed each fast stage eval
with the prior stage's deterministic artifact so meaningful behavior remains in
non-`heavy` specs. Reserve `heavy` for rare cross-stage integration smoke tests,
not for the only coverage of an individual stage.

- Upstream Waza docs:
  - [Writing eval specs](https://microsoft.github.io/waza/guides/eval-yaml/)
  - [Validators & graders](https://microsoft.github.io/waza/guides/graders/)
  - [YAML schema reference](https://microsoft.github.io/waza/reference/schema/)
  - [CLI reference](https://microsoft.github.io/waza/reference/cli/)
  - [Token limits](https://microsoft.github.io/waza/guides/token-limits/)

## When you need to…

- **Write or change graders / task YAML** (paths, `context_dir`,
  `snapshot`, grader nesting, verifying skill invocation, avoiding
  the `trigger` grader, disabling body injection in trigger specs) →
  [docs/waza-graders.md](docs/waza-graders.md).
- **Re-grade a previous run, watch a live run, or read log surfaces**
  (`waza grade`, `--debug`, session/transcript dirs, workspace
  monitoring) → [docs/waza-debugging.md](docs/waza-debugging.md).
- **Diagnose a hung or misbehaving run** (workspace leak, terminal
  buffering, silent hangs) →
  [docs/waza-caveats.md](docs/waza-caveats.md).
- **Validate YAML locally** (no Python/Node on this machine) →
  [docs/yaml-tooling.md](docs/yaml-tooling.md).
- **Write or run Pester tests for skill helpers** →
  [DEVELOPMENT.md](DEVELOPMENT.md).
