# Evaluation and evolution

## Evaluation goals

The evaluation suite separates native contracts, workflow safety, isolated
semantic checks, and blind head-document quality. Each layer reports its own
failure rather than relying on one end-to-end result.

The suite measures evidence accuracy, scope enforcement, workflow boundaries,
semantic sensitivity, and resistance to unnecessary-contract-language findings.

## Layers

| Layer | Purpose |
| --- | --- |
| 0. Rust and Pester tests | Validate state, PR resolution, structural scopes, evidence, feedback, rendering, and CLI receipts without models. |
| 1. Trigger evaluation | Validate explicit skill invocation boundaries. |
| 2. Workflow evaluation | Validate report refinement, approval gates, partial approval, and disclosure safety. |
| 3. Isolated check evaluation | Grade every semantic check against controlled fixtures, including zero-finding receipts. |
| 4. Blind head-document evaluation | Grade real-world head-document shapes without change-direction labels. |

## Native contracts

Model-free tests cover state version 3, zero-document Git comparisons, PR
provider records, structural scope selection, exact primary and supporting
quotes, feedback, verdict transitions, concurrent publication, and report
rendering. A scope test proves that primary evidence outside `touchedScopes`
fails while supporting evidence outside those scopes remains valid.

## Semantic fixtures

`checks.eval.yaml` remains an isolated primary suite with golden-master and
one-hunk fault fixtures. `e2e.eval.yaml` contains blind head-document tasks.
Blind tasks expose one neutrally named document and keep expected evidence and
quality classifications in grader-only metadata.

The quality corpus requires exact evidence and concrete reader consequences.
It permits longer technical prose when the text adds actionable contract
information. A grader rejects evidence from a different workspace source or a
span that does not reproduce the exact quote.

## Variance and promotion

Multi-trial tasks report individual results, pass@3, and pass^3. They preserve
internal paragraph order and can vary file or finding presentation order.
Repeated abstention, axis drift, and unstable reader consequences count as
variance.

A shared rule advances when it fixes a reproducible evidence-backed problem,
preserves native contracts, respects the workflow boundaries, passes the
isolated checks, and avoids false positives across blind invariance cases.
Expensive tooling requires a demonstrated improvement in consequential
findings.
