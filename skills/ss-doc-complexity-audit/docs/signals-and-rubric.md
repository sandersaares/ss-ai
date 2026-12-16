# Signals and rubric

## Preprocessing

The audit classifies each [reading unit](design.md#key-terms) before applying
signals:

- **API reference** contains API doc comments, generated or authored API pages,
  and CLI or configuration parameter references. It requires exact symbol
  alignment, complete contract detail, and little narrative padding.
- **Design documentation** contains design, implementation, architecture, and
  decision documents. It requires terms to appear after definitions, a clear
  problem-to-decision flow, and explicit actors, conditions, rationale, and
  consequences.

The prose extractor preserves exact source locations while excluding fenced
code, signatures, URLs, front matter, and Markdown link targets from prose
metrics. It keeps headings, labels, list fragments, and paragraphs in separate
populations so short fragments do not distort sentence statistics. It replaces
each inline code span with the neutral noun `Item`, preserving syntax without
allowing a long identifier to inflate character or syllable measures.

The audit loads a repository glossary and API symbol inventory when available.
For vocabulary-sensitive diagnostics, it reports the unadjusted value, the
value after masking approved terms and symbols, and the masked token share.
The masked share remains visible so a large glossary cannot make opaque prose
look simple without disclosure.

## Signal families

The audit combines three complementary signal families. A deterministic
counter can identify a candidate span, but it does not replace evidence about
the reader's task.

### Mechanical and advisory linguistic signals

This family covers:

- **surface and structural diagnostics**, including paragraph and sentence
  populations, sentence-length outliers, dependency depth, clause depth,
  modifier chains, and pre-verb length when locally validated parsers are
  enabled;
- **curated clarity patterns**, including filler, wordy substitutions,
  nominalization clusters, and passive clauses that hide the actor in a
  contractual statement;
- **acronym and jargon hygiene**, including an unexpanded first use, a
  one-off local acronym, or unfamiliar terminology not tied to a definition;
- **link and symbol alignment**, including authoritative resolution of
  explicitly required rustdoc, JSDoc, or internal-document references.

These checks distinguish authority:

- A reference that syntax or tooling requires to resolve is mechanical. A
  verified broken target can contribute to `Fail`.
- An inferred prose mention, proposed future API, or external symbol remains
  advisory unless authoritative evidence proves that the target should resolve.

Normative contract words such as `must`, `may`, and `should` do not count as
wordy hedge language. Such words often carry the meaning of the contract and
must survive wording changes.

### Terminology consistency

This family uses a repository glossary, the head API symbol table, and
provisional-concept anchors together.

A glossary records each concept's canonical term, definition, disallowed
synonyms, and version-scoped aliases. A symbol table contributes exact API
names. A provisional concept uses an inline definition or design decision when
the current change introduces a concept before the repository glossary records
it.

The checks answer distinct questions:

1. **Synonym drift:** Do two labels name the same concept? Known glossary
   aliases and evidence-backed co-reference can establish this identity.
2. **Term overloading:** Does one defined term carry two distinct meanings? The
   audit must show the definition and the competing sense.
3. **Underspecified or indirect labels:** Does a label omit an observable
   decision criterion, or does it replace a direct name with a vague reference?
   This includes an unqualified generic noun when the context contains several
   kinds, such as “the provider” when the reader must distinguish the options
   provider from other providers. Other examples include an unexplained
   “relevant failure” and “layer two” where a reader needs the named component.
4. **Unnecessarily complex terminology:** Does a stilted word replace an
   everyday word that carries exactly the same meaning without adding technical
   precision, such as “retains” for “keeps” or “exhausts” for “uses up”?
5. **Provisional concept consistency:** Do competing labels surround the same
   inline definition or design decision? The audit can ask the author to choose
   a canonical label without requiring an existing glossary entry.

Candidate extraction scans the reading unit and neighboring API material for
multiword phrases and repeated labels. Similarity never proves that two labels
refer to the same entity. The audit requires a glossary mapping or semantic
evidence before it reports synonym drift or term overloading. When identity or
sense remains uncertain, it emits a clarification question rather than a
violation.

Adherence statistics include their numerator, denominator, number of cataloged
concepts, evaluated reading units, and unresolved candidate count. These values
prevent a high rate on a small catalog from implying complete coverage.

### Evidence-backed semantic review

A semantic review evaluates its active axes separately. Every finding includes exact
quoted evidence and an explanation tied to the source. The reviewer abstains
when the domain intent is not established.

| Axis | Question | Required evidence |
| --- | --- | --- |
| 1. Information value and technical accuracy | Does the prose add contract information, and does it agree with authoritative code or design evidence? | The prose claim plus category-appropriate evidence: conflicting authority, missing expected authority, or the restated signature and the actionable information it obscures. |
| 2. Terminology consistency, definition, and specificity | Does the text drift between labels, overload a term, use a term before defining it, or replace an actionable name with an indirect label? | The competing or undefined usages, the shared concept or sense conflict, and `canonicalTerm` or a provisional-concept anchor. `canonicalTerm` carries the established glossary term, specific qualified term, or plain preferred word. |
| 3. Reader effort, ambiguity, and find-and-explain | Must the reader guess an actor, condition, scope, ordering, result, or cross-section relationship? | The ambiguous or scattered passages, a concrete plausible misreading, and a remedy. The remedy may add words when clarity requires them. |

Axis 2 is the primary axis for stilted terminology when an everyday word
carries the same meaning without losing precision and for broad labels that
drop a qualifier the reader needs to distinguish domain concepts. For these
findings, `canonicalTerm` carries the established glossary term, the specific
qualified term, or the plain preferred word; the reader does not need an
invented glossary entry for an otherwise evident repair. Axis 3 covers
ambiguous lifecycle boundaries, such as an unexplained point when a state
starts, freezes, updates, or ends, or a transition that says state is updated
without identifying the resulting state or target. Ordinary per-handle
cloning, such as describing a handle as a "cloneable handle", does not by
itself imply shared mutable state across clones. The audit does not invent a
clone-aliasing ambiguity when the text describes what happens to a handle
during relocation without claiming mutation across clones. Axis 3 also covers
obtuse, compressed wording that hides a concrete contract behind metaphor or
indirect phrasing. A longer plain-English statement is preferable when it
makes actor, timing, failure, or retry behavior explicit.

Axis 4 includes a document-level find-and-explain check. The reviewer names an
intended reader and task, then follows the document to verify that the reader can
identify who acts, under what condition, in what order, and with what result.
The reviewer cites all sections that the reader must reconcile, including
contradictory control flow, an assurance without its mechanism, or a value
defined far from its operational effect.

The semantic checks distinguish normal refinement from defects. A document may
state a general rule first and then document exceptions or special cases in an
immediately following paragraph or a dedicated section such as `Shutdown` or
`Error handling`. That structure is expected and passes
`factual-contradiction` and `scattered-reconciliation`. The first check applies
only when two passages make genuinely irreconcilable claims about the same
scenario. The second check applies only when a local step or rule makes an
unqualified operational promise, such as "always succeeds", or omits a
non-obvious prerequisite that silently breaks under a distant rule without any
local cue.

For `hidden-actor`, automatic event-driven state transitions such as
"Relocation updates the driver association when the context moves to a new
thread" describe a consequence of an event, not an unassigned obligation.
Report `hidden-actor` only when a passage states a required action or obligation
such as "must be flushed", "must be retried", or "is required to clean up" and
leaves genuinely ambiguous which component or caller must perform it.

## Empirical design lessons

Surface length, sentence length, syntactic depth, parenthetical counts, and
pattern hits can invite inspection, but never gate a pull request or establish
poor understandability. Real documentation comparisons show why.
Across four reviewed `arty_mio` and `fetch_mio` design and implementation
pairs, the clearer versions used more prose and often had longer sentences. The
pair totals rose from 3,039 to 4,376 prose words. Mean full-paragraph sentence
length moved from 10.6–13.2 words to 18.8–20.8 words. Sentences longer than 30
words rose from no hits to 17, while parenthetical passages and inline code also
increased.

Those larger values accompanied clearer actors, conditions, ordering,
invariants, and rationale. Common filler-pattern checks produced no hits in
either direction, and crude action-noun proxies changed inconsistently between
design and implementation documents.

These metrics remain advisory. They can trigger inspection or contextualize a
finding, but carry no mechanical gate and establish no poor-understandability
conclusion by themselves.

## Semantic trigger rules

The audit runs semantic review when any trigger applies:

1. A changed span affects an obligation, actor, default, exception, precondition,
   postcondition, timeout, retry, rejection, ownership, or ordering statement,
   even if the change contains one word.
2. A change adds or substantially rewrites prose. The initial heuristic boundary
   is at least 150 changed prose words; this separates obvious broad rewrites
   from cue-by-cue inspection, not a safety threshold. The substantive-prose
   fallback still reviews shorter consequential changes.
3. A mechanical diagnostic shows a structural, filler, acronym, jargon, or
   glossary outlier worth semantic inspection.
4. A terminology check finds candidate drift, overloading, an undefined
   provisional-concept conflict, or an underspecified label.
5. The user explicitly requests semantic review.

If those rules do not decide the question, the audit uses a conservative
substantive-prose fallback. It runs semantic review when a changed prose span
could affect the contract and the audit cannot rule out a reader consequence.
This covers cue-free actor substitutions and value-only default changes. The
fallback excludes pure formatting, whitespace, and link-target-only edits.

## Mechanical Status

Every applicable check records its own outcome:

- `Passed`: the check ran and verified conformance.
- `Violated`: the check ran and found a verified, change-introduced violation.
- `Unavailable` or `Errored`: the check could not produce trustworthy coverage.

The audit derives Mechanical Status in this order:

1. `Fail` when any applicable check has `Violated`.
2. `Incomplete` when no check has `Violated` and at least one applicable check is
   unavailable or errored.
3. `Pass` only when every applicable check has `Passed`.

A resolver crash is `Incomplete`, not `Fail` and not `Pass`. A verified broken
reference can produce `Fail` even when another check is unavailable; the report
still lists the unavailable check. The report always includes per-check outcomes
and the unavailable checks.

## Understandability Verdict state machine

The audit applies these mutually exclusive rules in order to active, validated
findings. Dismissed findings no longer participate.

1. **Semantic review did not run.** Emit `Not assessed` with
   `rejectionRecommended: false`.
2. **A valid human confirmation exists.** If a specific active finding binds a
   human confirmation to its `findingId` and exact `readerConsequence`, emit
   `Reject — Not understandable enough` with `rejectionRecommended: false`.
3. **A rejection-level finding awaits confirmation.** Emit
   `Targeted edits needed` with `rejectionRecommended: true`.
4. **An actionable finding remains.** Emit `Targeted edits needed` with
   `rejectionRecommended: false`.
5. **Semantic review completed without active actionable or rejection-level
   findings.** Emit `No material issue found` with
   `rejectionRecommended: false`.

`rejectionRecommended` is `true` only in rule 3. A confirmed rejection moves to
rule 2 and sets the flag to `false`, because the recommendation has become an
explicit human decision. Automated finding submission cannot create the
confirmation.

Confirmation belongs to one finding and one reader consequence. Editing that
reader consequence invalidates the confirmation. Dismissing the confirmed
finding removes its participation in the state machine. These bindings prevent a
different conclusion or a different consequence from inheriting the user's
approval.

## Anti-bias controls

The semantic reviewer:

- uses evidence before ranking and refuses a finding without an exact source
  span;
- requires a strictly shorter, lossless rewrite only for Axis 2;
- treats length alone as no finding and permits longer plain-English
  explanations of timing, failure, and retry rules;
- permits clarifying additions for accuracy, terminology, and reader-effort
  findings;
- abstains when co-reference, intent, or reader consequence is uncertain;
- uses a different authoring and review model family when live authorship is
  known;
- uses a fixed evaluation instrument rather than changing judges by authoring
  model during comparison;
- repeats selected analyses and swaps file or finding order without changing
  paragraph order inside a document.

The report presents disagreement, abstention, and missing coverage rather than
turning them into false confidence. See
[Evaluation and evolution](evaluation-and-evolution.md) for repeatability and
promotion criteria and [Workflow](workflow.md) for how users refine reports.
