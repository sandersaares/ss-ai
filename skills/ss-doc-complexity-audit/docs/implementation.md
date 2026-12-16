# `ss-doc-complexity-audit` implementation

## Architecture

The implementation separates agent judgment from deterministic state,
validation, and rendering:

```text
skill orchestration
    -> ss-ai doc-audit initialize
    -> versioned audit state
    -> semantic findings supplied by the agent
    -> ss-ai doc-audit validate-findings
    -> optional ss-ai doc-audit record-feedback
    -> ss-ai doc-audit render-report
```

`packages/ss-ai-doc-audit/` owns deterministic extraction, change attribution,
triggering, finding validation, state transitions, and report rendering.
`packages/ss-ai/src/doc_audit.rs` exposes that package through the `ss-ai`
executable.

The `gpt-6.1-terra` orchestration entrypoint implements the operational checklist
in [SKILL.md](../SKILL.md) as a
checklist-follower. `ss-doc-complexity-audit-worker`, running on
`gpt-6.2-sol`, owns Stage 2 semantic review and Stage 5 Step 1 learning
analysis. `ss-doc-complexity-audit-writer`, running on `mai-code-2`, owns
human-readable refinement and strictly approved Stage 5 Step 2 edits. The
entrypoint dispatches a `general-purpose` task with the corresponding explicit
model only when the named custom agent is unavailable. It never performs the
semantic work itself.

The `ss-ai` executable reaches the same command implementation through both
supported dispatch boundaries:

- `packages/ss-ai/src/main.rs` for binary dispatch; and
- `packages/ss-ai/src/command.rs` for `run` and `run_in` injected dispatch.

Tests cover both routes so direct and embedded command use cannot drift.

## Crate structure

The native crate uses one module per durable responsibility:

| Module | Responsibility |
| --- | --- |
| `lib.rs` | Re-exports the public API and documents the crate boundary. |
| `model.rs` | Defines versioned state, comparisons, reading units, genres, check outcomes, findings, feedback, and verdicts. |
| `prose.rs` | Extracts rendered prose, normalizes inline code, strips excluded structures, masks glossary terms, and computes advisory diagnostics. |
| `diff.rs` | Resolves and attributes merge-base, exact, and explicit-file comparisons across complete documents. |
| `triggers.rs` | Evaluates deterministic semantic triggers and the conservative substantive-prose fallback. |
| `validate.rs` | Validates evidence, schemas, concision and provisional terminology fields, Mechanical Status, and the ordered verdict state machine. |
| `report.rs` | Renders the self-contained deterministic Markdown report. |
| `state.rs` | Enforces the state-file version and coordinates replacement-safe reads, transactions, and atomic writes. |

The crate reuses workspace dependencies only and inherits the repository's
workspace lints. Public and internal nontrivial items document their role in this
architecture, their state invariants, and why significant design literals exist.

## `ss-ai doc-audit` command family

All subcommands use named arguments and emit bounded machine-readable receipts.

### `initialize`

`initialize` accepts a state directory and one scope:

- Git scope with a repository path and base/head refs or commits; or
- explicit files with optional position-matched baseline files.

It optionally accepts a glossary path, authoritative caller-supplied
mechanical-check outcomes, and forced semantic review. Changed internal links
remain `Unavailable` when the caller supplies no `internal-links` result; the
command does not resolve links itself. It resolves Git refs once, persists merge-base or exact
comparison provenance, extracts complete documents, computes diff attribution,
runs deterministic checks, and evaluates semantic triggers. It atomically writes
`audit-state.json`.

### `validate-findings`

`validate-findings` accepts a state directory and findings JSON. It verifies the
producer schema and every evidence span, marks a completed semantic review even
when findings are empty, recalculates Mechanical Status and Understandability
Verdict, and atomically updates state.

The command rejects an automated human-rejection confirmation. Only explicit
human feedback can create that state.

### `record-feedback`

`record-feedback` accepts a state directory and feedback JSON. It validates
explicit `kept`, `edited`, `dismissed`, `missed`, and rejection-confirmation
records, applies them to the stored findings, and recalculates the verdict.

A rejection confirmation includes the finding identifier, the exact reader
consequence, and rationale. Editing the reader consequence invalidates the
prior confirmation.

### `render-report`

`render-report` accepts a state directory and optional output path. It uses a
replacement-safe state read, renders the deterministic report, atomically
publishes the output path when supplied, and returns a receipt.

## Durable state and version compatibility

Persisted audit state contains `stateVersion: 2`. Every reader compares the
version before processing fields.

The implementation:

- accepts only version 2;
- rejects older, newer, missing, or malformed versions;
- performs no cross-version migration or coercion;
- provides no read-only recovery reader; and
- leaves incompatible state bytes unchanged.

Initialization, validation, and feedback updates acquire the transaction before
checking or reading existing state. Therefore, rejection cannot race with a
valid replacement and cannot rewrite incompatible bytes while reporting
failure. `render-report` uses a replacement-safe read so concurrent atomic state
publication yields either the complete old document or the complete new
document.

## State model

The state records:

- immutable scope and comparison metadata;
- resolved merge base for merge-base comparisons;
- complete reading-unit identities and source hashes;
- changed line spans and attribution mode;
- genre and prose metrics;
- per-check `Passed`, `Violated`, `Unavailable`, and `Errored` outcomes;
- semantic review completion (`NotRun` or `Completed`);
- triggers and unavailable checks;
- evidence-bearing findings;
- explicit user dispositions and rejection confirmations; and
- the derived Mechanical Status and Understandability Verdict.

The verdict fields enforce the [ordered state machine](signals-and-rubric.md#understandability-verdict-state-machine).
`rejectionRecommended` is true only for an active rejection-level finding that
awaits a matching human confirmation.

## File transactions and atomic publication

`state.rs` uses the `ss-ai-runtime` `FileTransaction` contract for read,
validate, and write sequences.

`initialize`, `validate-findings`, and `record-feedback` acquire the retained
transaction before reading existing state. They hold sibling locks while
validating and atomically publish the complete replacement before releasing
the transaction. No command performs an unlocked read-modify-write sequence.

Readers obtain stable file handles or another replacement-safe snapshot. A
concurrent replacement therefore cannot splice bytes from separate states into
one parse. Report output uses atomic publication, so `--output-path` always
names a complete Markdown document.

## Git comparison attribution

Pull-request mode resolves the base and head and computes their merge base once.
The persisted `comparison` metadata identifies `merge-base` and records the
resolved commit. The head and comparison-base documents provide full inputs.
This selection excludes target-only documentation changes on a diverged branch.

An explicit commit or range comparison records `comparison: exact` and uses the
named endpoints directly. Explicit file comparisons pair each head file with
its matching baseline or an empty baseline.

Attribution uses complete old and new documents, not only diff hunks. It catches
a deleted definition whose use survives elsewhere. The report distinguishes a
change-introduced regression from a pre-existing issue and emits only
introduced or worsened findings for the selected change.

## Prose extraction and masking

The extractor preserves 1-based line spans while removing YAML front matter,
fenced code, bare URLs, and Markdown link targets from prose measurements. It
replaces inline code with `Item` for grammatical analysis and retains the
inline-code count separately.

Glossary masking uses case-insensitive whole-phrase matching. The state records
unadjusted word count, masked token count, masked token share, and both raw and
masked vocabulary-sensitive values. Large masked shares remain visible rather
than silently asserting a favorable adjusted result.

## Source evidence validation

Every evidence span in a finding contains its own `sourcePath`, line range, and
character range. This rule applies to the primary quoted span, competing
terminology spans, overloaded senses, cross-document definitions, and any
authoritative code or design reference.

Validation resolves the path inside the target reading-unit snapshot and verifies
the exact substring at every supplied location. Cross-document evidence is valid
when each span independently identifies and matches its document.

The validator rejects missing paths, ranges outside the source, mismatched
quoted bytes, and evidence bound to a different source revision.

## Finding-specific contracts

### Concision

An Axis 2 `Concision` finding contains:

- the quoted bloated span;
- a `preservedClaims` account; and
- a shorter rewrite.

The validator counts prose words after applying the same extractor normalization
and requires the rewrite to be strictly shorter. It does not require a shorter
rewrite for accuracy, terminology, or reader-effort findings because a correct
clarification can add detail.

### Terminology

A terminology finding shows the canonical term or provisional anchor, all
competing usages, and the reader consequence. A provisional concept may rely on
an inline definition plus at least two competing usage spans. It does not
require a pre-existing glossary entry.

Drift or overloading cannot rely on lexical similarity alone. The producer
must supply a known glossary mapping or evidence for co-reference or sense
shift.

### Human rejection confirmation

Automated validation never creates a confirmed rejection. `record-feedback`
requires an explicit confirmation record bound to a specific finding identifier
and reader consequence. Validation recomputes the verdict and invalidates
confirmation after an edit to that consequence.

## Report rendering

The renderer uses a deterministic section order and records:

- scope, audience, and comparison provenance;
- Mechanical Status and per-check outcomes;
- Understandability Verdict;
- terminology findings and questions;
- accuracy, concision, and reader-effort findings;
- advisory diagnostics; and
- execution diagnostics.

The report is self-contained. It distinguishes a completed semantic review with
zero findings from `NotRun`, names unavailable checks, and never omits an
unavailable check because another check produced `Fail`.

## Test and evaluation integration

Layer 0 Rust tests sit beside the crate and in
`packages/ss-ai-doc-audit/tests/`. They use test-scoped temporary directories
managed by `tempfile::TempDir` and
exercise:

- extraction and masking;
- merge-base and exact attribution;
- deterministic triggers and fallback;
- Mechanical Status and unavailable resolvers;
- evidence spans, concision, and provisional terminology;
- feedback and verdict transitions; and
- concurrent transaction and replacement publication behavior.

Pester tests under `tests/ss-doc-complexity-audit/` exercise the real
`ss-ai doc-audit` commands, including registration in the native test consumer
list so the executable exists before those tests run.

The Waza lanes under `evals/ss-doc-complexity-audit/` isolate trigger routing,
stubbed workflow and disclosure boundaries, and semantic contrastive quality.
Programmatic PowerShell graders live under
`dev/ss-doc-complexity-audit/evals/`. The complete evaluation architecture
appears in [Evaluation and evolution](evaluation-and-evolution.md).

The publishable paired quality corpus includes the MIT-licensed
`microsoft/oxidizer#867` (`seatbelt`) public API documentation from
`half_open_mode.rs` and `abandoned_policy.rs`. Blind and directional cases use
isolated neutral filenames and the quality metadata records only verified
evidence anchors.

The user-visible behavior and terminology appear in [Design](design.md).
[Workflow](workflow.md) defines the interactive and approval-gated boundaries;
[Signals and rubric](signals-and-rubric.md) defines the contracts validated by
the native command.
