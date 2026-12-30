# Evaluation design

## Purpose and scope

This document defines valid LLM evaluations for `ss-ai`. It helps contributors choose the least
expensive layer that can verify a behavior and keeps each evaluation focused on a real user outcome.

An evaluation belongs in an LLM lane only when language-model judgment, skill activation,
coordination, or user interaction is part of the behavior under test. Put deterministic parsing,
validation, state transitions, and provider interactions in automated tests instead of spending LLM
tokens on behavior that a compiler-backed test can verify.

## Three-layer verification boundary

Apply the three layers from the most deterministic and least expensive option to the most realistic
option. Each layer protects a distinct boundary; a higher layer does not replace a lower layer.

### Rust-first deterministic tests

Put deterministic behavior in fast Rust tests whenever production Rust can exercise the contract
directly. Cover CLI parsing, inventory queries, sharding defaults, refusal gates, schema parity, and
offline provider transactions at this layer.

Use Pester only at PowerShell and script boundaries where PowerShell owns the behavior under test.
Do not use an LLM evaluation to recheck a deterministic assertion that an automated test can make.

The `ss-ai-eval` crate is the deterministic evaluation checking boundary. Its
generic declarative check engine validates Waza context, persisted artifacts,
receipts, and tool telemetry, with specialized commands only for shared domains
such as Cargo dependency tidiness and mutation-test decisions. Tests under
`packages/ss-ai-eval/tests/` verify those behaviors without model calls. Waza
invokes the binary through `dev/Invoke-EvalTool.ps1`; suite fixtures are prepared
by the corresponding `dev/hooks/Prepare-*.ps1` hook.

### Stage decomposition and pre-seeding

Decompose workflows into bounded, independently evaluable instruction modules or subagents with
explicit immutable file-backed handoffs. Pre-seed each fast stage evaluation from the preceding
stage's validated artifact so meaningful behavior remains in non-`heavy` specs. Reserve `heavy`
for rare cross-stage integration smoke coverage, never as the only coverage for an individual
stage.

### Single-subagent evaluations

Multi-stage skills delegate bounded work to custom subagents defined under `agents/` (such as
`ss-review-worker` or `ss-autoreapprove-worker`), each with its own declared model and tool set. A
single-subagent evaluation sends a real assignment — or a deterministically malformed assignment —
directly to that subagent definition instead of running the full coordinator workflow. This tests
one delegated stage in isolation while keeping its real assignment boundary.

Before adding standalone evaluations for multiple subagents in a skill, validate the evaluation
harness on one subagent first. Verify that Waza runs that subagent the same way the coordinator
does in real use — with the subagent's declared model, context window, tool set, and the initial
assignment prompt that `ss-ai` generates for it — and that the grader checks a single attempt with
no follow-up coaching.

### Realistic user-facing evaluations

Realistic user-facing evaluations use natural user requests to exercise activation, orchestration,
judgment, and production artifact generation. Trigger evaluations measure whether the user intent
selects the intended skill. Workflow evaluations start from realistic state and grade the resulting
repository or provider outcome.

## Prompt realism contract

Every user-facing prompt must read like a message that a real user could send. The prompt supplies
the user's intent and relevant context without exposing the evaluation's expected answer or internal
workflow.

### Permitted prompt scoping variations

A prompt may vary from an ordinary live request only through these scoping variations:

- **Local fixture substitution:** Point the agent at a local worktree, snapshot, or captured provider
  state instead of a live remote.
- **Phase entry and stop boundary:** State which workflow phases already have persisted state and
  where the agent should stop.
- **Natural human decision:** State a user's choice at a human decision gate in ordinary language,
  without exposing an internal field, schema, or control instruction.

These variations scope a real request; they do not add test instructions.

### Forbidden prompt content

Do not place evaluation machinery in a prompt. In particular, a prompt must not contain:

- Stub commands or stub script names that the agent must invoke.
- Test-only JSON schemas, fields, or filenames.
- Prose report templates or required response labels.
- Coordinator dispatch recipes, `task` tool instructions, assignment JSON templates, or other
  instructions for simulating the coordinator.
- Model, reasoning, profile, or delegation overrides.
- Expected verdicts, defects, blockers, accept or reject lists, or other leaked answers.
- Trigger coaching, including instructions to invoke a skill and then stop.

## Blinding and contrasting scenarios

Prompts, fixture package and repository names, file paths, comments, and captured messages must stay
neutral. None of them may reveal an expected verdict, defect, edit, or branch of the workflow.

When contrasting scenarios share the same user intent and differ only in pre-seeded state, use the
exact same prompt. For example, an approval scenario and a blocking scenario must differ in their
fixtures, not in wording that hints at the expected outcome. Document the pairing in evaluator-only
task metadata (such as the task YAML `description` field or a YAML comment, never in `inputs`) so
maintainers keep the paired prompts identical when editing either task.

## Grading contract: production outcomes and transparent telemetry

Grade durable production outcomes. Depending on the skill, a grader may inspect repository files,
native `ss-ai` phase artifacts and journals, test execution outcomes, provider state, or user-facing
delivery output. Use native runtime telemetry such as `runs[].transcript` and
`runs[].session_digest` when the observable behavior itself is the contract.

When a skill calls an external tool or service (such as `gh`, `az`, or an HTTP API), the
evaluation harness may stand in for that external tool and record what the skill sent — for
example, with an offline `gh` or `az` wrapper on `PATH`, or a local mock HTTP server. The harness
records these calls transparently while the skill invokes the normal tool name. Never ask the agent
in the prompt to call a test-only script to log its own actions.

Do not grade unschematized prose with regular expressions or wording matches. Do not require a
particular PowerShell variable name, cmdlet, pipeline shape, or equivalent implementation syntax.
Execute the generated behavior in an isolated environment and inspect its observable result, exit
behavior, and persisted state.

Represent task-specific check values as declarative JSON under
`evals/<skill>/expectations/`. The generic typed check engine parses those
records, so the grading contract remains explicit and covered by deterministic
crate tests without a custom per-scenario grader implementation.

## Turn-zero acceptance and recovery isolation

Every standard evaluation must pass on turn zero — meaning on the first attempt, without retries,
coordinator `write_agent` coaching of a subagent, or ad-hoc repair of failed output. Run the actual
skill or subagent definition under `agents/` without a model or reasoning override.

Turn-zero acceptance does not forbid user interaction. Scenarios where the skill is expected to ask
the user a question (for example, via `ask_user` or by pausing at a human decision gate) are valid
turn-zero evaluations: pausing to ask the expected question — or continuing after the user answers
it — is part of the normal workflow, not a retry or coaching intervention.

Put retry and recovery behavior in dedicated recovery tasks. A recovery task states the realistic
failure condition and grades the production recovery outcome; it does not make a standard task pass
through intervention. Never relax a grader to hide a rejection, retry, or failed attempt.

## Harness and fixture lifecycle

`before_run` performs suite-wide fixture preparation before Waza discovers tasks. It must not encode
per-task behavior or write task-specific files into each task workspace.

Deliver per-task state through `context_dir`, `inputs.files`, or fixtures prepared by the harness
before task execution. Resolve these paths from the active checkout root as described in
[the Waza path conventions](waza-graders.md#paths-are-resolved-against-cwd-not-the-yaml-file).
Do not use per-task writes to `WAZA_WORKSPACE_DIR` as an evaluation mechanism.

Keep a small, high-signal set of ≤ 3 workflow evaluations per skill while the
methodology matures. Park additional candidate scenarios in [the repository backlog](../TODO.md)
instead of retaining low-signal or redundant tasks. Trigger evaluations remain separate from this
workflow-evaluation limit.

## Review checklist for new evaluations

An evaluation is ready only when every applicable check passes:

- [ ] **Deterministic boundary:** A Rust test, or a Pester test for a PowerShell boundary, cannot
  verify the behavior more directly.
- [ ] **Real user prompt:** The prompt reads like a genuine user request and uses only a permitted
  scoping variation.
- [ ] **Stage isolation:** Each independently meaningful stage has bounded pre-seeded coverage;
  `heavy` integration coverage does not substitute for it.
- [ ] **Blinding:** Prompts, fixture names, paths, comments, and captured messages reveal no expected
  answer or required branch.
- [ ] **Contrasting prompt parity:** Scenarios that share user intent use identical prompts when only
  pre-seeded state differs, and document their pairing in evaluator-only task metadata.
- [ ] **Production-facing grading:** The grader checks real outcomes, runtime telemetry, or calls
  recorded transparently by a harness mock for an external tool, without an agent-called stub or
  test-only schema.
- [ ] **Turn-zero acceptance:** The actual skill or subagent definition completes one attempt
  without coaching, retries, or ad-hoc repair.
