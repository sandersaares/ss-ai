# `ss-doc-complexity-audit` design

## Purpose

The skill audits changed technical documentation for concrete reader
understandability problems. It reads each affected document as a complete
reading unit and reports one ordered Understandability Verdict.

The audit runs eight independent semantic checks:
`factual-contradiction`, `synonym-drift`, `term-overloading`,
`unqualified-generic-term`, `stilted-terminology`, `hidden-actor`,
`ambiguous-lifecycle-boundary`, and `scattered-reconciliation`. The review
records every executed check even when it finds no issue.

## Key terms

A **reading unit** is a complete document that a reader can open independently.
A **touched scope** is one structural item affected by the selected comparison.
Markdown headings and Rust documentation-comment blocks define these scopes.

An **Understandability Verdict** is the ordered semantic decision for one
audit. It is `Not assessed`, `Targeted edits needed`,
`Reject — Not understandable enough`, or `No material issue found`.

## Design tenets

### Read complete documents and scope findings structurally

Workers use full retained head `content` to understand context. They select
primary evidence only from `touchedScopes`, including preexisting issues in a
touched structural item. Supporting evidence can cite any retained head
content or supporting source.

### Require evidence

Every finding cites an exact span and explains a concrete reader consequence.
Every evidence record uses one head source, so it does not carry a snapshot
selector. The audit abstains when identity, authority, intent, or consequence
remains uncertain.

### Preserve technical substance

The audit does not reward short text in isolation. It accepts clarifying
additions when they make actors, conditions, ordering, exceptions, or
results explicit.

### Keep human authority explicit

Automated review can recommend targeted edits. Only explicit feedback can
confirm that a specific finding and exact reader consequence warrant rejection.

### Protect private content

Session state and feedback remain local by default. Public fixtures use
independently written examples rather than private pull-request prose.

## Document map

- [Signals and rubric](signals-and-rubric.md) defines the semantic checks and
  verdict.
- [Workflow](workflow.md) defines audit, feedback, and approval boundaries.
- [Evaluation and evolution](evaluation-and-evolution.md) defines the
  repeatable evaluation layers.
- [Implementation](implementation.md) describes how the native command realizes
  this design.
