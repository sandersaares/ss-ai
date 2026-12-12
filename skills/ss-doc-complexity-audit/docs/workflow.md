# Workflow

## Invoke the audit (operational checklist Stage 1)

A user starts an audit with an explicit pull-request or documentation request:

```text
Execute /ss-doc-complexity-audit on <PR link>
```

The skill treats the request as a review task, not a request to rewrite the
documentation automatically. It identifies the comparison, affected reading
units, intended audience evidence, neighboring API material, glossary, and any
available symbol or link authority.

The skill only runs when explicitly invoked by name (for example,
`/ss-doc-complexity-audit`). Implicit requests—even when they ask for a pull
request's documentation understandability, terminology consistency, or semantic
complexity—as well as ordinary code review, typo repair, and first-draft
authoring do not invoke it automatically.

## Discover and analyze the scope (operational checklist Stage 1)

The audit identifies changed Markdown and source files with modified doc
comments. It also includes neighboring module documentation and public items
that may anchor a term or an API reference.

The audit analyzes the complete base and head reading units rather than isolated
diff fragments. Full-document analysis catches regressions such as deleting an
acronym definition while leaving its later use unchanged. Diff attribution then
limits reported regressions to findings introduced or worsened by the selected
change.

For pull-request mode, attribution uses the resolved merge base. Exact commit
or range comparisons use the explicit exact comparison. A blind file audit uses
an empty baseline, which makes it eligible for evaluation but does not claim to
represent a real pull request.

## Run deterministic checks (operational checklist Stage 1)

The deterministic pass applies the preprocessing and
[mechanical and terminology signals](signals-and-rubric.md#signal-families) to
each complete reading unit. It compares head with the chosen base using the same
extractor and glossary.

The pass emits:

- per-check outcomes (`Passed`, `Violated`, `Unavailable`, or `Errored`);
- unverified or unavailable checks;
- source spans and attribution;
- advisory linguistic and terminology diagnostics; and
- deterministic semantic triggers.

The report keeps counts and rates paired with their denominators. A small change
cannot appear more severe merely because its warning rate moves from one of
three to two of three.

## Run triggered semantic review (operational checklist Stage 2)

The audit runs semantic review when a contract-related cue, substantial prose
change, deterministic outlier, terminology candidate, explicit request, or
conservative substantive-prose fallback requires it. A one-word obligation or
default change receives semantic review. Pure formatting, whitespace, and
link-target-only changes do not invoke the substantive-prose fallback by
themselves. An explicit request or
`--force-semantic` still selects them for review.

The semantic reviewer produces findings only with exact evidence and an
axis-appropriate remedy. A concision finding includes a lossless shorter
rewrite. Accuracy, terminology, ambiguity, and document-level
find-and-explain findings may require more detail rather than less.

The reviewer abstains or emits a question when identity, domain intent, or the
reader consequence cannot be established.

## Emit the Markdown report (operational checklist Stage 3)

The report is self-contained and uses a stable structure:

1. **Scope and comparison**
2. **Mechanical Status**
   - hard blocks;
   - per-check outcomes;
   - unavailable checks.
3. **Understandability Verdict**
4. **Terminology consistency**
5. **Information value, accuracy, and reader effort**
6. **Lossless concision**
7. **Advisory diagnostics**
8. **Findings and questions**
9. **Execution diagnostics**, including comparisons, trigger decisions, and
   unavailable coverage. Semantic model/rubric provenance and reviewer
   abstentions are not inferred or recorded unless the persisted state supplies
   them explicitly.

Each finding identifies its axis, source path, exact span, reader consequence,
remedy, and diff attribution. Mechanical Status and Understandability Verdict
remain separate even when both appear in the opening scorecard.

## Refine the report interactively (operational checklist Stage 4)

The user can give direct feedback on the report, for example by dismissing a
false synonym match, correcting a rewrite that drops a precondition, or naming a
missed terminology drift.

The skill updates the Markdown report and records an explicit disposition:
`kept`, `edited`, `dismissed`, or `missed`. The user can also confirm a
rejection-level finding by naming that finding and accepting its exact stated
reader consequence.

Report refinement does not create a worktree, modify a repository, or open a pull
request. Raw feedback remains in session-local state by default.

## Propose durable learning (operational checklist Stage 5)

The skill supports a separate, two-step approval-gated learning loop.

### Step 1: Analyze and propose

The skill reads retained findings and verbatim feedback from session state. It
traces each lesson to the source that owns the behavior:

- a skill-wide rubric or trigger belongs in `ss-ai`;
- a repository term or alias belongs in that repository's glossary or
  instructions;
- a report-only preference remains local;
- an ambiguous lesson remains a proposal rather than a silent rule.

Step 1 can produce a concrete diff proposal, target repository, visibility, and
minimal synthetic regression case. It performs no worktree change, repository
write, or pull-request operation.

A global `ss-ai` change requires a repository-independent reason and a
contrasting case that shows how the change applies without breaking a different
repository. Repeated one-off preferences stay in report configuration or a
repository-local source instead of altering the global rubric.

### Step 2: Apply approved changes

The skill executes only after explicit approval. The approval can cover the full
proposal or a partial proposal, such as edit A but not edit B. Step 2 applies
only the approved edits to the approved target. It records no write and opens no
pull request for an unapproved edit or repository.

The implementation boundary verifies the exact approved proposal before it
writes. A changed proposal requires renewed approval.

## Disclosure safety

Private pull-request prose and contract details stay session-local by default.
The learning loop never copies them into a public `ss-ai` fixture, including by
anonymizing names or identifiers.

When a lesson is safe to share, the skill writes an independently authored
synthetic example that reproduces the pattern without preserving private wording
or facts. When independent expression is not safe or credible, the shared
fixture is omitted. The proposal states that omission.

Any visible report or proposed diff remains in the target repository's
disclosure boundary. A public target receives stricter review than a private
target; target visibility appears in the Step 1 proposal.

## Global-rubric overfitting guards

Before the skill proposes a shared `ss-ai` change, it requires:

- a causal link from feedback or measured failure to the owning shared rule;
- a repository-independent rationale;
- a contrasting case from another plausible documentation style or repository;
- a synthetic regression or perturbation where the behavior can be tested safely;
- a check for conflict with necessary contract language and genre differences;
- an evaluation result rather than one successful anecdote.

The evaluator reports per-case and per-pair behavior. It does not promote a
change merely because that change improves an aggregate result or the session's
original case.

## Optional repository-owned CI and shadow-mode integration

A repository integration can reuse the same audit receipts as:

- **shadow mode**, which emits a non-blocking report and collects only
  observational telemetry; or
- **CI mode**, which blocks on verified deterministic Mechanical Status
  failures.

The repository wrapper owns scheduling, telemetry collection, and gating. CI can
fail for a verified broken required reference or an explicitly
disallowed glossary term. It reports `Incomplete` when an authoritative check
cannot run. CI never converts an unconfirmed understandability recommendation
into a confirmed rejection and never blocks solely on length, style signals, or
an opaque semantic score.

Shadow-mode silence remains unlabeled. It does not count as acceptance or
dismissal. Only explicit interactive dispositions enter learning metrics.

See [Signals and rubric](signals-and-rubric.md) for trigger and verdict behavior
and [Evaluation and evolution](evaluation-and-evolution.md) for fixture-based
promotion criteria.
