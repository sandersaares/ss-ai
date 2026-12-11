# Skill calibration

This procedure learns from explicit session evidence without weakening the
audit's authority boundaries.

## Step 1: Analyze and propose

Inspect retained findings, dispositions, report diagnostics, and verbatim
feedback from session-local state. Do not rely on conversational recollection.
For each possible lesson:

1. Trace the observed behavior to the exact rule, rubric paragraph, glossary,
   report instruction, or configuration source that owned it.
2. Explain the causal link: why that existing source produced the result and
   why changing it at that location can change future behavior.
3. Choose the narrowest target:
   - keep a one-off personal preference report-only;
   - put a repository term, alias, or local convention in that repository's
     glossary or instructions;
   - propose a shared `ss-ai` change only for a general rubric, trigger, schema,
     or workflow behavior.
4. Produce a minimal exact diff, target repository, target repository
   visibility, causal rationale, and safe regression example when applicable.
5. For a global `ss-ai` proposal, include a repository-independent rationale
   and a contrasting case showing why the edit generalizes across distinct
   documentation styles without breaking necessary contract language.
6. Apply the following disclosure rule:
   - never copy private PR prose, identifiers, or contract details into a public
     `ss-ai` fixture;
   - do not treat renaming or anonymizing copied private prose as safe;
   - use an independently authored synthetic example that reproduces only the
     general pattern; and
   - omit the shared fixture when safe independent expression is not credible.

Show the exact proposed diff, target repository, and `public`, `private`, or
`internal` visibility before requesting approval. State omitted fixtures and
why they were omitted.

Step 1 performs **zero writes**. It creates no Git worktree, commit, pull request,
fixture, or session outside the current report-analysis state.

## Step 2: Apply approved changes

Proceed only when the user supplies explicit approval that identifies approved
items and targets. Treat the Step 1 diff as immutable proposal input:

1. For every approved target repository, create a new worktree.
2. Apply only the exact approved edits at their stated source locations.
3. Do not apply a declined, unmentioned, or ambiguously grouped edit.
4. Do not reinterpret approval for one item as approval for another item.
5. If the diff, target, or repository visibility changed after approval, stop
   and request fresh approval.
6. Validate the changed repository, commit, and open a separate PR for each
   approved target repository.

Return the PR URLs, targets, and concise applied changes. If a proposed item was
not approved, leave it entirely untouched and report it as unapplied.

## Calibration guardrails

Prefer a local rule over a global rule when the evidence depends on one
product's vocabulary, audience, or conventions. Promote a global change only
when a causal source, contrasting case, and reproducible evaluation support it.
Silent reports and unlabeled findings do not count as acceptance. Explicit
`kept`, `edited`, `dismissed`, and `missed` dispositions remain the evidence for
interactive calibration.
