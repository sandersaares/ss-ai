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

Before setting an ambiguity finding actionable under `readerEffort` or
`terminology`, identify the concrete decision the intended reader makes from
the stated passage. Demonstrate two plausible readings that change when, how, or
whether the operation behaves. A genuine antecedent ambiguity that changes
operation timing or behavior meets this test. Abstain when the readings differ
only on adjacent design or protocol details the passage does not claim, such as
a full collision-disposition protocol where the passage only states what is
preserved. Do not require internal readiness rules or other external detail
from a short summary. `concision` findings instead require genuine filler or
redundancy and a strictly shorter lossless rewrite. `accuracy` findings require
a demonstrated contradiction or unsupported factual claim.

## Axis 1: Accuracy & Signal Value

Ask whether the prose adds contract information and agrees with authoritative
evidence. Report a finding when a claim is contradicted, unsupported, materially
outdated, or a distracting restatement that obscures an actionable guarantee.
Include the prose claim and the conflicting or absent authority. Distinguish
factual error from missing documentation; abstain if authority cannot establish
which meaning is intended.

In a directional comparison, report changed behavior when authoritative
implementation evidence contradicts the head, the head contradicts itself, or
the head omits an operational condition a caller still needs. Do not infer a
factual error from the baseline-to-head difference alone.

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
tightly. Length alone is never a finding. Do not flag clear plain-English prose
under Axis 2 because it spells out timing, failure semantics, retry rules, or
other required conditions at greater length. Flag genuine filler and duplicated
ordering or structural cues only when they add no distinct operational claim.
For example, shorten “must first validate and then, only after validation has
succeeded” to “must validate before” when the surrounding operation supplies the
same claims. Abstain when separate sentences distinguish guarantees, such as
the scope of a failure versus survival of the runtime, or state that later
requests fail without invoking providers.

## Axis 3: Terminology Consistency

Ask whether the text maintains one meaning and label for each established
concept. Look for:

- **synonym drift** supported by glossary identity or explicit co-reference;
- **term overloading**, where a defined term acquires a distinct sense;
- **underspecified or indirect labels** that omit the named component or
  decision criterion a reader needs, including an unqualified generic noun
  where several kinds exist in context, such as “the provider” when the reader
  must distinguish an options provider from other providers;
- **stilted or unnecessarily complex terminology** where an everyday word
  carries the same meaning without losing technical precision; and
- **provisional concepts** introduced by the current change without a glossary
  entry.

When competing labels for the same concept (synonym drift), reuse of one term
for distinct meanings (term overloading), an unqualified generic noun, or
stilted or unnecessarily complex wording is the root cause of reader
confusion, report the finding under `terminology` as the primary axis rather
than `readerEffort` or `concision`.

A provisional concept needs an inline definition span and at least two
competing usage spans. Supply `canonicalTerm` with the established glossary
term, the specific qualified term when an unqualified generic noun is ambiguous,
or the plain preferred word when the wording is stilted. An existing glossary
entry is not required to identify the qualified term or plain preferred word.
Lexical similarity alone does not prove identity. If co-reference or sense
remains uncertain, ask a question or abstain rather than report a violation.

## Axis 4: Reader Effort

Ask whether a reader must guess the actor, condition, scope, ordering, result,
exception, or relationship. A remedy may add words. Include a concrete plausible
misreading and the shortest clarifying action that resolves it.

Look for ambiguous timing and lifecycle boundaries, including statements that a
value keeps or retains state without saying when that relationship starts or
becomes fixed. Flag obtuse, compressed phrasing that hides a concrete behavioral
contract behind metaphor or stilted wording. A longer plain-English explanation
of the actor, timing, failure, or retry rule is preferable to a short opaque
sentence.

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
- Do not flag established domain or technical vocabulary, or clear plain-English
  phrasing, when the scope and timing boundary are explicit.
- Do not report length alone, and do not flag explicit plain-English prose under
  Axis 2 merely because it is longer than a compressed alternative.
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
