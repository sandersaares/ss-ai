# Documentation understandability rubric

Review complete, changed reading units against the retained base, then report
only introduced or worsened findings. Treat source measurements as prompts for
evidence review, not as proof.

## Evidence for every finding

Use a stable `findingId`, one primary `evidence` span, and optional
`supportingEvidence`. Each span independently carries:

- `sourcePath`;
- exact `quote`;
- inclusive 1-based `startLine` and `endLine`;
- inclusive 1-based `startColumn` and `endColumn`.

The selected range must reproduce the quote exactly. Cross-document evidence
must identify and match each source independently. State a concrete reader task
and consequence in `summary` and `readerConsequence`. Prefer authoritative
symbols, implementation, tests, glossary entries, or design decisions over
lexical similarity.

## Axis 1: Accuracy & Signal Value

Ask whether the prose adds contract information and agrees with authoritative
evidence. Report a finding when a claim is contradicted, unsupported, materially
outdated, or a distracting restatement that obscures an actionable guarantee.
Include the prose claim and the conflicting or absent authority. Distinguish
factual error from missing documentation; abstain if authority cannot establish
which meaning is intended.

## Axis 2: Lossless Concision

Ask whether a passage can become strictly shorter without removing a claim,
condition, exception, ordering requirement, guarantee, or rationale. A
`concision` finding must include:

- `preservedClaims`, listing every technical claim the rewrite retains; and
- `proposedRewrite`, whose prose word count is strictly lower than the original
  quote.

Normative `must`, `may`, and `should` carry meaning and cannot disappear as
filler. If concise wording would lose or weaken a claim, abstain from Axis 2.
Marginal shortening of prose that is already clear and concise is not
actionable when it yields no material reduction in reader effort or verbosity.
Do not report an Axis 2 finding merely because a few words can be rephrased more
tightly.

## Axis 3: Terminology Consistency

Ask whether the text maintains one meaning and label for each established
concept. Look for:

- **synonym drift** supported by glossary identity or explicit co-reference;
- **term overloading**, where a defined term acquires a distinct sense;
- **underspecified or indirect labels** that omit the named component or
  decision criterion a reader needs; and
- **provisional concepts** introduced by the current change without a glossary
  entry.

When competing labels for the same concept (synonym drift) or reuse of one term
for distinct meanings (term overloading) is the root cause of reader confusion,
report the finding under `terminology` as the primary axis rather than
`readerEffort` or `concision`.

A provisional concept needs an inline definition span and at least two
competing usage spans. Supply `canonicalTerm` for an established glossary term.
Lexical similarity alone does not prove identity. If co-reference or sense
remains uncertain, ask a question or abstain rather than report a violation.

## Axis 4: Reader Effort

Ask whether a reader must guess the actor, condition, scope, ordering, result,
exception, or relationship. A remedy may add words. Include a concrete plausible
misreading and the shortest clarifying action that resolves it.

Perform a document-level **find-and-explain check**: name an intended reader and
task, then follow the document to verify that the reader can determine:

1. who acts;
2. under which condition;
3. in what order;
4. with what result; and
5. where each necessary definition or mechanism appears.

Cite every section the reader must reconcile. Report scatter or contradiction
only when the extra work creates a concrete reader consequence.

Do not flag concise public API documentation or high-level contract statements
merely because they omit internal implementation details (such as private code
mechanics) or do not exhaustively enumerate external sub-criteria (such as
every validation rule or error code) when the stated actor, condition, and
contractual promise are already clear.

## Abstention rules

- Do not treat long sentences, dense syntax, technical vocabulary, or inline
  code as findings without evidence of reader impact.
- Do not require shorter wording for Accuracy, Terminology, or Reader Effort.
- Do not infer that a proposed future API must resolve as a current symbol.
- Do not convert an unavailable check, unresolved authority, or ambiguous
  co-reference into Mechanical `Fail` or a semantic violation.
- Do not confirm rejection automatically. Human confirmation must bind to the
  exact `findingId` and `readerConsequence`.

## Axis selection

Select the axis that names the smallest concrete repair:

| Condition | Axis |
| --- | --- |
| The text conflicts with a technical contract or adds no useful signal. | `accuracy` |
| A strictly shorter rewrite preserves all claims. | `concision` |
| One concept has competing labels or one term has competing senses. | `terminology` |
| The reader must infer an actor, condition, ordering, result, or scattered relationship. | `readerEffort` |
