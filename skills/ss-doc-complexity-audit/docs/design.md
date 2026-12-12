# `ss-doc-complexity-audit` design

## Purpose

`ss-doc-complexity-audit` reports how changed technical documentation fares on
the configured deterministic checks and helps a maintainer decide whether the
text is understandable to its intended reader.
It reviews complete reading units and attributes new or worsened findings to the
selected change.

The skill answers three separate questions:

1. Does the documentation violate an explicit mechanical or project rule?
2. Does the text contain signals that may make reading or use difficult?
3. Does the available evidence show a material reader-understandability problem?

A readability score cannot answer these questions alone. Necessary technical
precision can require long sentences, specialized terms, and detailed
conditions. The audit therefore preserves explicit contracts and evaluates
concrete reader consequences instead of rewarding short text in isolation.

Semantic review runs nine independent checks: `factual-contradiction`,
`lossless-bloat`, `synonym-drift`, `term-overloading`,
`unqualified-generic-term`, `stilted-terminology`, `hidden-actor`,
`ambiguous-lifecycle-boundary`, and `scattered-reconciliation`. Each check has
one parent axis and its own fail and abstention criteria. A producer can run one
or more checks in isolation or run all checks as a full audit, and it records
the executed IDs in `checksRun` even when it reports no findings.

## Operating model

A user invokes the skill on demand:

```text
Execute /ss-doc-complexity-audit on <PR link>
```

The skill produces a self-contained Markdown report that separates:

- **Mechanical Status**, which records conformance to deterministic checks; and
- **Understandability Verdict**, which records the result of evidence-backed
  semantic review.

The report remains useful for direct reading, team discussion, and inclusion in
a pull-request review. The user controls report refinement and any durable
learning change. A repository-owned CI or shadow-mode integration can consume the same audit
receipts and block only on verified mechanical failures; the audit does not
provide scheduling, telemetry storage, or a blocking runner.

## Key terms

A **reading unit** is a documentation target a reader can open independently,
such as an API reference page, a module overview, or a design document.

A **Mechanical Status** is the result of deterministic checks for one audit. It
is `Pass`, `Fail`, or `Incomplete`; it does not state whether the prose is
understandable.

An **Understandability Verdict** is the result of the ordered semantic-decision
rules for one audit. It is `Not assessed`, `Targeted edits needed`,
`Reject — Not understandable enough`, or `No material issue found`.

A **canonical term** is the approved name for a concept in a repository,
product, or API version.

**Synonym drift** is the use of an unapproved competing label for the same
concept. Approved version-scoped aliases do not constitute drift. **Term
overloading** is the reuse of one defined term for two distinct meanings.

A **provisional concept** is a new concept introduced by a change but not yet
recorded in a repository glossary or API symbol inventory. Its inline definition
or design decision anchors its meaning for the audit.

**Lossless concision** is shortening a passage by removing dispensable wording
without changing its technical substance. A **lossless rewrite** is the shorter
passage that preserves every technical claim, condition, exception, ordering
requirement, guarantee, and design rationale in the original passage.

A **find-and-explain check** follows an intended reader and task across a
document. It verifies that the reader can determine who acts, under what
conditions, in what order, and with what result without reconciling scattered or
apparently contradictory passages.

An **adjusted metric** is a reproducible diagnostic computed after masking
approved domain terms and API symbols. The report always presents it with the
unadjusted metric and masked token share.

## Design tenets

### Separate independent questions

The audit does not collapse mechanical conformance, warning signals, and
semantic understandability into one score. Each result states the evidence and
the limit of its conclusion.

### Keep deterministic evidence reproducible

Mechanical checks use full-document inputs, explicit per-check outcomes, and
exact change attribution. The report names unavailable checks instead of
converting missing coverage into a failure or a pass.

### Treat length as a signal, not a goal

Surface length, sentence length, and syntactic density can direct attention to a
passage, but they do not prove that the passage is hard to understand. The audit
never blocks solely because text is long or because a score changes.

### Preserve technical substance

The audit favors concrete explanations of actors, conditions, ordering,
exceptions, and rationale over empty brevity. A concision finding must include a
lossless rewrite; other semantic fixes may need additional words.

### Require evidence for semantic findings

Every semantic finding cites exact source spans and explains a reader
consequence or a conflict with authoritative evidence. The reviewer abstains
or asks a question when identity, intent, or meaning is uncertain.

### Keep human authority at decision boundaries

The skill may recommend targeted edits. It does not confirm that a document
deserves rejection without explicit human confirmation bound to a specific
finding and its stated reader consequence. It also does not publish durable
learning changes without separate approval.

### Protect repository boundaries and private content

Session feedback remains local by default. Shared `ss-ai` regression fixtures
use independently written synthetic examples, not copied or anonymized private
pull-request prose.

## Document map

- [Signals and rubric](signals-and-rubric.md) defines preprocessing, signal
  families, trigger behavior, Mechanical Status, and the Understandability
  Verdict state machine.
- [Workflow](workflow.md) defines the user-visible audit, report refinement,
  approval-gated learning loop, disclosure safeguards, and optional companion
  operation.
- [Evaluation and evolution](evaluation-and-evolution.md) defines the repeatable
  test and evaluation layers, including the primary golden-master and
  fault-injection suite, secondary real-world regression suite, fixture
  protocol, variance reporting, telemetry, and promotion rules.
- [Implementation](implementation.md) explains the native crate, command
  boundary, durable state, concurrency, evidence validation, and integration
  points that realize this design.
