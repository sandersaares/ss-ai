# TODO

Improvement ideas to revisit when the repo matures.

## Tooling

- **Investigate Windows atomic replacement error 1175.** The publication
  integration test `native_git_assessment_and_guarded_publication_have_exact_effect_boundaries`
  intermittently fails when `TEMP`, `TMP`, and `TMPDIR` point to a writable
  directory inside the checkout. The default temporary directory passes.
  Identify why `ReplaceFileW` cannot remove the destination before changing
  `packages/ss-ai-runtime/src/file.rs`; error 1175 does not distinguish
  contention from a permanent permission failure.
- **Add PSScriptAnalyzer.** Ship a `PSScriptAnalyzerSettings.psd1` and
  a CI lint job for `skills/**/*.ps1`, `evals/**/*.ps1`, and
  `tests/**/*.ps1`. Cheap insurance for a repo whose product is
  PowerShell scripts.
- **Add an `.editorconfig`.** Lock indentation and EOL conventions.
- **Generated nvm fixture on Ubuntu.** Correct the generated `nvm.sh`
  syntax exercised by `SsReviewReportTools.Tests.ps1`, including its real
  POSIX-shell activation guard.
- **Bash startup test output.** Isolate the interactive-shell assertion in
  `tests/BashEnvironment.Tests.ps1` from distribution startup banners, which
  can precede the environment value being checked.
- **Evaluation cache/task publication.** Assess shared access to
  `dev/ss-cargo-deps-tidy/evals/Generate-FoloFullTask.ps1` and add transaction
  protection where needed; use disposable checkouts for standalone preparation.

## Deferred evaluation scenarios

- **`ss-quad`.** Add role/model routing, write-boundary enforcement,
  peer-review readiness, and todo-completion-gate / checkpoint goal-review
  scenarios when Waza SDK telemetry preserves managed dispatch and write-tool
  arguments. Cover Challenger intake routing for initial substantive
  assignments and substantive mid-session pivots, trivial-work and
  unattended-session exemptions, the clean fast path, Navigator bypass, and
  the non-recursive `ss-quad-challenger` subagent boundary. Cover coordinator
  translation of terse technical subagent questions into plain-language
  options, practical consequences, and a concrete example without changing
  the underlying decision.
- **`ss-review`.** Add focused stage, managed-worker, and heavy end-to-end
  scenarios after the methodology is proven. Add adverse worker-boundary
  scenarios, including partial detection recovery, when deterministic harness
  fault injection is available.
- **`ss-autoreapprove`.** Add workflow variants, managed-worker scenarios, and
  heavy cache-reuse end-to-end coverage after the direct-dispatch pilot is
  proven. Specifically retain Azure DevOps self-authored requests, excess
  scope, external-bot-only changes, and freshness revalidation as deferred
  scenarios.
- **`ss-test-audit`.** Add a multi-clarification structured coverage audit
  graded through native reports and journals.
- **`ss-review-proactor`.** Add an optional LLM-level pending-question
  preservation scenario alongside the deterministic ownership gate.

## Skill design

- **Split `ss-review` into stage modules.** Extract the inlined Phase 3
  deduplication procedure into `phase-3-deduplication.md`, Phase 4 synthesis
  into `phase-4-synthesis.md`, and Phase 6 through Phase 8 audit and publication
  into `phase-6-8-audit-and-publication.md`. Each module must declare immutable
  input and output artifact headers so a stage can run independently.
- **Extract autoreapproval focus-area preparation.** Move that procedure from
  `skills/ss-autoreapprove/SKILL.md` into
  `skills/ss-autoreapprove/focus-area-preparation.md` with explicit cache,
  generation, and ready-artifact handoffs.
- **Add non-recursive `ss-quad` coordination evals.** Once the concurrent eval
  redesign lands, add a negative trigger eval proving that a dispatched
  subagent prompt does not invoke `ss-quad`. Add a non-`heavy` real-worker
  eval that dispatches the managed `ss-quad-builder` on `mai-code-2` without
  model overrides or disabled delegation, verifies direct completion with
  zero `ss-quad` invocations and zero nested `task` or `create_session`
  dispatches from structured events, and pairs negative traces with grader
  regression tests.
- **Add pre-seeded synthesis and classification evals.** Once the Phase 4 and
  Phase 5 stage modules have independent artifact boundaries, add focused
  non-`heavy` evals for synthesis and classification. Keep `heavy` for rare
  cross-stage integration smoke tests.

- **Measure and improve `ss-review` efficiency.** Compare representative
  reviews with pinned inputs, recording cold preparation, worker occupancy,
  context reads, total model usage, and finding quality. Use the results to
  select changes to preparation, dispatch, or writeup; do not infer model
  latency from native coverage measurements. See
  [dev-env#109](https://github.com/sandersaares/dev-env/issues/109),
  [dev-env#111](https://github.com/sandersaares/dev-env/issues/111),
  [dev-env#113](https://github.com/sandersaares/dev-env/issues/113),
  [dev-env#114](https://github.com/sandersaares/dev-env/issues/114), and
  [dev-env#116](https://github.com/sandersaares/dev-env/issues/116).
- **Evaluate independent finding verification.** Compare a post-deduplication
  verifier with the detector's disconfirming check on pinned cases, including
  valid findings and unresolved evidence. Introduce a verification stage only
  if it improves review outcomes enough to justify its cost. See
  [dev-env#106](https://github.com/sandersaares/dev-env/issues/106) and
  [dev-env#107](https://github.com/sandersaares/dev-env/issues/107).
- **Evaluate earlier finding deduplication.** If measurements show that
  duplicate writeups are a substantial cost, compare earlier deduplication
  against the current workflow and account for recovery and coverage. See
  [dev-env#104](https://github.com/sandersaares/dev-env/issues/104).
- **Evaluate finding writeup quality.** Compare reader-ready writeups with
  later refinements across representative reviews, checking that shorter prose
  preserves evidence, uncertainty, and material trade-offs. See
  [dev-env#116](https://github.com/sandersaares/dev-env/issues/116).
- **Exercise preparation failure recovery.** Run the controlled orchestration
  evaluation and extend it to cover grouping and focus-area worker failures
  while unrelated workers continue. See
  [dev-env#115](https://github.com/sandersaares/dev-env/issues/115).
- **Evaluate model-driven focus-area preparation.** Use the fixed instruction
  fixture to exercise preparation with a temporary cache, checking preserved
  scope and relevant references without loading personal instruction roots.
- **Type remaining workflow errors.** Distinguish invariant failures at coverage,
  worker-input and focus preparation boundaries when a caller needs to identify
  them without matching diagnostic text.
- **Type prepared final-review publication plans.** Replace repeated JSON shape
  recovery with a shared typed representation across planning and publication.
  Complete this when provider payloads and journal records serialize the typed
  operations at their external boundaries. Tracked by
  [ss-ai#53](https://github.com/sandersaares/ss-ai/issues/53).
- **Deduplicate the workspace-flag exception list** (`std`, `alloc`,
  `clap/default`, `argh/default`, ...). Currently described twice in
  [`skills/ss-cargo-deps-tidy/SKILL.md`](skills/ss-cargo-deps-tidy/SKILL.md)
  - once as prose under "Workspace-level feature flags" and once as
  inline PowerShell arrays in stage 6. A single source of truth (e.g.
  emitted by `ss-ai cargo inventory`) would avoid drift, but
  representing both the data and the rationale concisely is non-trivial.
  Needs more design thought.
- **Cargo inventory/expectation readers.** Add schema-checked reading commands
  for the native Cargo inventory and its graders' expectation records.

## Migration design decisions

- Capture lock files are tool-owned. Detecting externally created hard-link
  aliases is not needed for the supported lock creation workflow.
- Instruction reference expansion uses the selected source location and its
  root mapping. The snapshot producer does not resolve references.
- The focus-cache refresh interval is checked against its complete positive
  range before its only division in `compute_descriptor`. A separate internal
  type would not remove a repeated check.
- The focus-generation build script reports build errors directly to Cargo.
  Application recovery categories have no consumer there, so adding a runtime
  build dependency only for error-type uniformity is unnecessary.
- Cache maintenance retains integer timestamps. Replacing them with Jiff
  timestamps would require compatibility handling for existing sentinel and
  out-of-range values without improving the current whole-second calculation.
- Source spans still require source lookup, range ordering, bounds and
  nonblank-content checks after parsing. A separate nonzero line type would
  not remove these checks. Reference outcomes retain their validated wire
  representation because a separate enum and conversion would duplicate the
  persisted schema without simplifying its boundary diagnostics.
- Saved-request diagnostics retain their existing validated read and write
  boundaries. A separate wrapper would require additional mutation machinery
  without protecting an unchecked caller.
- Workflow errors distinguish the finding, decision, source-selection and
  saved-request invariants that have concrete test consumers. Other projection,
  anchor and rendering failures retain classified application errors; an
  exhaustive error type for each diagnostic would add a taxonomy without a
  caller that needs it.
