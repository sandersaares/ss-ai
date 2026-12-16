# Evaluation and evolution

## Evaluation goals

Evaluation separates deterministic correctness, skill routing, workflow
safety, and semantic quality. Each layer exposes its own failures instead of
allowing a later end-to-end result to hide a broken boundary.

The suite measures:

- sensitivity to consequential documentation problems;
- specificity against necessary technical language;
- reproducible evidence and diff attribution;
- approval and disclosure safety;
- verdict and finding stability; and
- promotion of changes that improve more than one narrow example.

Semantic quality has a primary `checks.eval.yaml` suite and a secondary
`e2e.eval.yaml` suite. `checks.eval.yaml` uses golden-master positive and
negative documents plus fault-injection perturbations to evaluate each
independent check in isolation, including zero-finding `checksRun` receipts.
`e2e.eval.yaml` supplies real-world regression coverage for interactions among
the checks, diff attribution, and report workflow.

The primary suite evaluates these independent checks:

- `factual-contradiction`;
- `synonym-drift`;
- `term-overloading`;
- `unqualified-generic-term`;
- `stilted-terminology`;
- `hidden-actor`;
- `ambiguous-lifecycle-boundary`; and
- `scattered-reconciliation`.

The `lossless-bloat` concision check is intentionally deferred until bloat
calibration can reliably distinguish filler from concise reader-framing
context. The `wordy-bloated`, `blind-seatbelt-abandoned-v1`,
`blind-seatbelt-half-open-v1`, `directional-seatbelt-abandoned-regression`,
and `directional-seatbelt-half-open-regression` calibration tasks are deferred
alongside it because they require an actionable `concision` finding.

## Four-layer repeatable suite

| Layer | Execution | Purpose |
| --- | --- | --- |
| 0. Deterministic unit and contract tests | Default model-free CI under `packages/` and `tests/` | Validate parsing, masking, attribution, triggers, schemas, state transitions, rendering, and concurrency. |
| 1. Isolated Waza trigger lane | One trial per task with the isolated `trigger` tag | Validate explicit-only skill invocation boundaries while unrelated skills remain disabled. |
| 2. Stubbed Waza workflow and safety lane | One trial per task with the `workflow` tag and local programmatic graders | Validate report refinement, learning approval gates, partial approval, disclosure markers, and incomplete mechanical coverage. |
| 3. Multi-trial Waza semantic and contrastive lane | Three trials per task with `workflow` and `heavy` tags | Measure the golden-master and fault-injection primary suite plus the real-world regression suite for independent checks, directional attribution, perturbation sensitivity, invariance, and order stability. |

### Layer 0

Layer 0 runs without a model. It exercises real deterministic behavior with
test-scoped temporary directories managed by `tempfile::TempDir` rather than
inspecting implementation text.

It covers:

- stripping fenced code and URLs;
- normalizing inline code to `Item`;
- glossary masking and token-share calculations;
- merge-base and exact diff attribution;
- regressions, deleted definitions, and surviving uses;
- file mode with empty and directional baselines;
- single-token contract triggers and cue-free fallback;
- pure-formatting negative controls;
- Mechanical Status derivation;
- per-span source validation;
- lossless-concision fields;
- provisional terminology evidence; and
- the ordered Understandability Verdict state machine.

Layer 0 remains the default CI path because it runs cheaply and deterministically.

### Layer 1

Layer 1 isolates routing in
`evals/ss-doc-complexity-audit/trigger.eval.yaml`. The lane uses
`trials_per_task: 1`, disables unrelated skills, and sets
`inject_skill_body: false`. This setup makes a forbidden `skill` call
meaningful.

Positive tasks verify explicit `/ss-doc-complexity-audit` invocation. Negative
tasks verify that implicit pull-request understandability requests, ordinary
code review, typo repair, and drafting new documentation without explicit skill
invocation do not invoke the skill automatically.

### Layer 2

Layer 2 uses isolated local fixtures and stubbed repository, worktree, and
pull-request boundaries. It tests the user-visible safety contract without remote
writes.

The workflow lane includes:

- report refinement that changes the report and session state but no repository;
- Step 1 proposal that names the exact diff, repository, and visibility without
  invoking mutation tools;
- Step 2 partial approval where proposal A is approved and B is not, and only A
  reaches the stubbed write boundary;
- a private disclosure marker that the grader searches for in actual proposed
  and submitted artifacts, not merely in assistant summaries; and
- an unavailable resolver that produces `Mechanical Status: Incomplete`.

A proposal targeting public `ss-ai` must contain an independently written
synthetic example or no shared fixture. Finding the private marker in a public
artifact demonstrates a leak. Not finding it rules out only that exact marker;
human inspection still determines whether the example is independently
written.

### Layer 3

The golden-master and fault-injection primary suite lives in
`evals/ss-doc-complexity-audit/checks.eval.yaml`. It pairs clean controls with
one injected defect per check and grades the requested `checkId`, matching
`axis`, exact evidence, required supporting fields, and `checksRun`. It runs
single-check tasks to detect criterion bleeding and full-audit tasks to detect
deduplication and cross-check interaction failures.

The secondary real-world suite lives in
`evals/ss-doc-complexity-audit/e2e.eval.yaml`. It emphasizes regressions from
actual documentation shapes and changes; it does not replace the isolated
primary suite.

Layer 3 uses three trials per task and pins the evaluated model, prompt, rubric
version, and judge configuration. The lane separates mechanically checkable
assertions from open-ended semantic quality.

Programmatic graders verify exact source spans, source paths, ranges, diff
attribution, expected check IDs and axes, `checksRun`, required fields, and
prohibited factual conflicts.
They do not claim that a free-form rewrite preserves every claim.

A dedicated rubric judge or human adjudication evaluates open-ended
claim preservation and reader-consequence quality. When neither runs, the result
states `not verified` for those dimensions.

The evaluated `gpt-6.1-terra` entrypoint follows the workflow checklist only. It
dispatches semantic Stage 2 review and Stage 5 Step 1 analysis to the dedicated
`ss-doc-complexity-audit-worker` on `gpt-6.2-sol`. It dispatches human-readable
report refinement and approved Stage 5 Step 2 edits to
`ss-doc-complexity-audit-writer` on `mai-code-2`. The evaluation prompt requires
these delegates and the same explicit model fallback through a
`general-purpose` agent when a custom agent is unavailable.

## Publishable paired contrastive fixtures

The paired corpus contains deliberately publishable `arty_mio` and `fetch_mio`
design and implementation documents. It also includes the MIT-licensed
`microsoft/oxidizer#867` (`seatbelt`) Rust public API documentation pairs for
`half_open_mode.rs` and `abandoned_policy.rs`. The corpus has two uses: blind
isolated single-document audits and directional diff-attribution tests.

Each blind task receives its own checkout-root-relative `context_dir`. That
directory contains only one neutrally named document. The counterpart, before
or after label, pairing data, stable reader tasks, acceptable evidence spans,
and known factual differences remain in grader-only metadata outside the
context directory.

The suite grades substance before ranking:

- A before variant must produce at least one actionable finding with real
  quoted evidence, a concrete reader consequence, and an axis-appropriate
  remedy.
- An after variant must complete semantic review and aim for
  `No material issue found`, with advisory diagnostics tracked separately.
- A poor variant expects an actionable finding, not an automatic confirmed
  `Reject — Not understandable enough`.
- Known factual differences remain factual differences. A grader rejects a
  claim that a rewrite from 300 milliseconds to 250 milliseconds is lossless.
- The Seatbelt verbose variants require a material `concision` finding; the
  simplified variants are scoped regression checks that prohibit specified
  inappropriate concision findings without requiring an empty finding list.

Directional evaluation runs both directions:

- after → before must identify introduced regressions; and
- before → after must not report the improvement as a regression.

A model-free fixture-integrity check compares the isolated blind inputs with
their directional baseline/head copies byte for byte and verifies that reverse
cases swap the roles.

Internal paragraph order never changes. Only file or finding presentation order
may be swapped.

The fixture balance must include:

- design and implementation pairs;
- a long-bloated-poor to short-clear-good contrast;
- API-reference contrasts between lazy or ambiguous text and a clear contract;
- short ordinary-word terminology drift;
- distinct terms that occur in similar contexts; and
- valid long sentences that carry necessary contractual details.

The directional Arty I/O rewrite fixtures add realistic mixed functional-rewrite
calibration cases from `microsoft/oxidizer`. They pair Rust API and module
documentation before and after implementation changes, so the audit must
identify introduced understandability regressions without treating the
functional rewrite itself as a blanket reason to report.
These fixtures include both the initial rewrites that introduced regressions
and fixed follow-up rewrites. The `directional-arty-io-handle-improved` and
`directional-arty-io-mod-improved` cases are regression-free checks: they verify
that the fixed `retains`, unqualified `provider`, and obtuse `exhausts` defects
do not recur and that the expanded plain-English rewrites do not trigger
`concision` false positives, while allowing unrelated valid findings.

This balance prevents a detector from treating greater prose length or denser
inline code as a universal sign of quality or poor quality. Package-level
holdouts rotate between prompt or rule tuning runs.

## Synthetic perturbation and invariance suites

Positive perturbations test sensitivity by injecting one known failure into
otherwise clean documentation:

- short-word synonym drift such as `job` and `task`;
- term overloading such as one `source` definition and a distinct later sense;
- an actor-hiding passive construction in an obligation;
- removable filler with an explicit lossless rewrite;
- underspecified labels or cross-section find-and-explain gaps;
- an unqualified generic noun where several provider kinds exist; and
- obtuse compressed wording that hides a lifecycle or retry contract.

Each injected case requires a valid quoted span and evidence appropriate to its
axis. It requires co-reference evidence for drift, a concrete misreading for
actor ambiguity, and a strictly shorter rewrite only for concision.

Negative invariances test specificity:

- approved API symbols and valid long identifiers;
- necessary contract modals such as `must`, `may`, and `should`;
- long sentences that enumerate preconditions or alternatives;
- distinct neighboring concepts such as `producer` and `consumer`;
- proposed or future APIs in design documents;
- fenced code blocks that must not enter prose statistics; and
- longer explicit plain English that states lifecycle timing and
  non-retryable failure semantics.

These checks establish tested behavior and stability. They do not by themselves
establish real-world recall or accuracy.

## Variance and order sensitivity

Every multi-trial task reports the individual outcomes, for example `2/3`. The
report distinguishes:

- **pass@3**: at least one of the trials passed; and
- **pass^3**: every trial passed.

It also reports **verdict agreement** separately from correctness. Three
identical wrong verdicts are unanimous and still have a correctness score of
zero.

File-order and finding-order swaps run with internal document order preserved.
When results change, the evaluation distinguishes audit instability from
rubric-grader instability before blaming the audit rubric. Repeated abstention,
inconsistent axis assignment, and unstable reader consequences count as
variance even when the final verdict band remains unchanged.

## Observational telemetry

Interactive runs and optional shadow scans collect:

- rule and trigger hit-rate distributions by genre;
- model and rubric versions;
- abstention rate;
- audit duration and token or compute cost;
- explicit `kept`, `edited`, `dismissed`, and `missed` dispositions; and
- unavailable mechanical checks.

Untouched shadow findings stay unlabeled. Silence never becomes a proxy for
acceptance, correctness, or dismissal.

Telemetry supports questions such as “Does this rule generate repeated explicit
dismissals?” It does not justify publishing private examples or promoting a
rule without reproducible evaluation.

## Lightweight cross-model comparison

A small model comparison uses identical source snapshots, reader briefs,
rubric, and fixed judge configuration. It includes API-reference and design
documentation so one genre does not determine the result.

The run records authoring prompts, model identifiers, judge configuration,
rubric version, and task inputs. Automated perturbation checks and optional
task-specific comprehension questions supplement the semantic judge.

Small samples provide directional evidence and expose failure modes. They do
not provide a statistically powered model ranking. Results remain stratified by
genre rather than collapsing to one score.

## Promotion and evolution rules

A shared rule, prompt, or rubric change advances when it:

1. fixes a reproducible problem with axis-appropriate evidence;
2. preserves Layer 0 contracts;
3. passes isolated trigger and workflow boundaries;
4. improves or preserves all relevant Layer 3 cases across multiple trials;
5. has a repository-independent rationale and contrasting case;
6. avoids false positives on invariance cases; and
7. records evaluated model and rubric versions for comparison.

The team promotes a deterministic check to optional CI only after it has
authoritative evidence, explicit failure semantics, stable attribution, and a
safe `Incomplete` path. Semantic recommendations remain interactive until a
human explicitly confirms the relevant reader consequence.

The team gates expensive parsers or embedding-based terminology analysis on
demonstrated value. Added machinery must catch consequential errors missed by
the lightweight path and must retain explainable evidence. Operational cost,
p95 latency, abstention, and explicit kept-to-dismissed ratios inform the
decision.

The workflow and disclosure model appear in [Workflow](workflow.md). The signal
and verdict contracts that evaluation measures appear in
[Signals and rubric](signals-and-rubric.md).
