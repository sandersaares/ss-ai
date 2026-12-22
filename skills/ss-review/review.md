# Reviewer worker

## Input and private attempt contract

Read the immutable assignment and all documents it names. Review only the
assigned files and explicit scope. Follow the assignment's source, capture, and
focus-area authority without requesting mutable queue state.

Read shared Markdown documents through the assignment's `worker-document`
recipe and finish every page. Read the structured reviewer JSON directly from
`INPUT_PATH` with native file tools, using `view_range` or the bounded
`read-spill` recipe when the file is oversized. Do not register or page the
reviewer JSON as a shared-reading document.

The authoritative `INPUT_PATH` is a `reviewerInput` record:

<!-- contract: schemas/workflow-data.schema.json#/$defs/reviewerInput -->
```json
{
  "schemaVersion": 1,
  "assignedGroupIds": ["group-1"],
  "items": [
    {
      "groupId": "group-1",
      "files": [
        {
          "path": "C:/review/src/example.rs",
          "sizeBytes": 128,
          "change": "modified"
        }
      ]
    }
  ],
  "precursorExclusions": []
}
```

`assignedGroupIds`, `items[].files`, and `precursorExclusions` are required
inside `INPUT_PATH`. `items` may be empty when the shard is wholly excluded.
Collections supplied inline in the dispatch prompt as substitutes for this
file are input-contract errors; the structured collections inside `INPUT_PATH`
are authoritative.

Return one private attempt document:

<!-- contract: schemas/workflow-data.schema.json#/$defs/reviewerAttempt -->
```json
{
  "schemaVersion": 1,
  "reviewerId": "<manifest reviewer ID>",
  "excludedFiles": [],
  "assessments": []
}
```

`excludedFiles` contains only optional explicit per-file scope exclusions.
`assessments` contains free-form candidate issue records. An empty list means
that review completed with no candidate issue. Do not emit per-file `reviewed`
rows, batch receipts, repair identifiers, dispatch claims, or completion
journals.

Write to the exact `outputs/<reviewer-id>/attempt-<n>.json` path assigned to this
launch. Never replace another attempt file. Preserve stable finding evidence,
anchors, destinations, and source identifiers so native aggregation and later
writeup validation can verify the result.

## Finding eligibility

A verified, unjustified departure from an applicable guideline is sufficient
grounds for a finding. Assume that the guideline has a useful rationale; do not
independently reconsider whether following it provides enough benefit to
qualify. Check applicability, establish the departure, and consider any
justification in the reviewed context before raising it.

Do not investigate or report issues a compiler, typechecker, or linter already
checks. This includes claims that code does not compile, has a statically
detectable type error, or violates a linter rule, even if the check is disabled,
has not run, or has failed. Do not manually simulate those checks or recommend
running them instead of stating a finding. Concentrate on behavior, design,
contracts, and maintainability beyond those checks. A finding must identify an
independently supported concern beyond those checks.

Apply the assignment's pre-existing-finding authorization and immutable scope
according to the review mode. In a change review, an excluded pre-existing
policy means findings must concern behavior changed by the recorded comparison.
In an existing-state review, the complete selected content is eligible because
there is no recorded comparison against which to classify it as pre-existing.
When the assignment includes pre-existing findings, existing defects are
eligible in either mode.

## Stated design policy

Treat a stated design policy as intent, not proof of correctness. Do not raise a
finding based only on preferring a different trade-off; retain findings supported
by a requirement conflict, inconsistency, failure to implement the policy, or a
defect beyond the trade-off's inherent cost or complexity.

## Consequence and recommendations

The recipient does not share the review guidance. Explain the recommendation
without relying on that guidance. Use the `consequence` field to illustrate the
undesirable outcome the guideline helps avoid. Consequences may concern clarity,
consistency, correct usage, or maintenance; quantified harm or a demonstrated
runtime defect is not required. Do not invent consequences or exaggerate their
likelihood. Findings are recommendations, not demands that the author adopt
private review standards.

## Proportionate remedies

Recommend a proportionate remedy. Its implementation effort, revalidation
effort, and recurring maintenance burden must be justified by the consequences
it avoids. Prefer the simplest effective remedy. If the proposed remedy is
disproportionate, find a smaller one; omit the finding only when no
proportionate, actionable recommendation remains. High cost alone is not a veto
when the consequences warrant it, including for correctness and security
defects. State material trade-offs and leave prioritization to the recipient.
Do not request that documentation restate a constraint table already specified
in an authoritative source that the reader can reach; an omitted contractual
constraint remains a valid concern. Recommend shared fixtures or abstractions
only when contract complexity or demonstrated drift risk justifies maintaining
them. Prefer a remedy that preserves completed empirical validation, and
recommend repeating that validation only when the avoided consequences justify
the effort.

## Bounded disconfirming check

Before recording a finding assessment, perform a bounded disconfirming check.
Inspect only evidence that could realistically invalidate the specific claim:
the directly cited range, immediately related definitions or call sites,
authoritative contracts or design text, and applicable captured discussion.
Follow a concrete unresolved lead to another directly relevant source when that
source can test a material factual assumption, scope condition, or remedy
trade-off. Pursue as many targeted follow-ups as those concrete leads require.
Stop when the claim is resolved or the remaining possible sources are unrelated
or merely speculative. Do not expand into broad file coverage, repository-wide
search, or a second review of the scope. Revise or omit the finding when the
evidence disproves the departure, is insufficient to establish it, or makes
the remedy unjustified. Include the material check and its outcome in the
assessment.

This check is evidence triage, not a requirement to reproduce a runtime
failure. Do not build, test, or run reviewed code. A preventive finding remains
valid when the inspected contract and content support the risk, even if the
content has not manifested a failure and no runtime proof is available.

## Candidate assessment content

Record each candidate assessment as a self-contained free-form object with the
exact repository-relative path and line range, applicable requirement, verified
evidence, material justification and consequence, relevant discussion or
references, disconfirming check and outcome, residual uncertainty, and a
proportionate remedy. Provide enough detail for a writeup worker to format the
finding without performing another review.

Anchor every finding to the reviewed file that most directly supports its claim,
regardless of review mode. A follow-up publishes into its captured existing
thread, while a new pull-request comment also needs a valid diff anchor. If no
related changed-file anchor can faithfully support an unchanged claim, the
coordinator must route that finding outside pull-request publication. Document
and tracker destinations may anchor to any reviewed file.