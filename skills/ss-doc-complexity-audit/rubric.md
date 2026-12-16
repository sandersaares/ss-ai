# Documentation understandability rubric

Review complete head reading units. Read all retained `content` as context, but
select primary finding evidence only from the unit's structurally affected
`touchedScopes`. This rule permits findings about preexisting problems inside a
touched structural item and excludes findings based only on untouched items.

## Shared Evidence & Abstention Contract

Every finding uses a stable `findingId`, one primary `evidence` span, and the
applicable `checkId` with its matching `axis`. Every evidence span contains the
exact `quote`, `sourcePath`, and inclusive 1-based `startLine`, `endLine`,
`startColumn`, and `endColumn`. The selected range must reproduce the quote
exactly. Cite and validate each source independently.

Primary `evidence` must fit wholly inside one touched scope for its source path.
Supporting evidence may cite retained head content anywhere in a reading unit
or a retained `supportingSources` entry. Evidence spans do not contain a
`snapshot` field.

Every finding states a concrete reader decision in `readerConsequence`. For
ambiguity findings, describe at least two plausible readings that change when,
how, or whether the documented operation behaves. Prefer verified API,
implementation, test, glossary, or design evidence over lexical similarity.

Every completed review supplies a non-empty `checksRun` containing unique
canonical `CheckId` values. Every finding's `checkId` must appear in that array.
The relational `factual-contradiction`, `synonym-drift`, `term-overloading`,
`unqualified-generic-term`, and `scattered-reconciliation` checks require at
least one `supportingEvidence` span at a source location distinct from the
primary `evidence`.

Abstain when:

- the identity, intent, co-reference, authority, or reader consequence remains
  uncertain;
- the remedy would require only stylistic preference rather than a criterion
  below;
- long text, dense syntax, technical vocabulary, or inline code has no
  demonstrated reader impact;
- a passage omits private implementation detail that its stated public contract
  does not promise;
- a proposed future API is not established as a current symbol; or
- a check is unavailable or unresolved.

Absence of external authority warrants abstention only for an external factual
claim. It never excuses an internal contradiction between two statements in the
audited documentation. A cross-reference can resolve scattered qualification,
but it cannot make incompatible claims compatible.

## Independent Check Catalog

Run each check against its own definition. Do not report a passage under one
check because it fails a different check, and do not broaden an unambiguous
pass into nearby failure criteria.

### Accuracy

#### factual-contradiction

- **Check ID:** `factual-contradiction`
- **Parent Axis:** `accuracy`
- **Definition:** Detect two incompatible factual claims in audited
  documentation, or an audited claim incompatible with verified authoritative
  code or API behavior.
- **Fail Condition:** The exact primary evidence and authoritative or
  contradicting evidence make genuinely irreconcilable factual claims about
  the same documented scenario. A difference between old and new text alone is
  not a contradiction. Missing documentation is not a contradiction.
- **Pass / Abstain Condition:** Pass when the claims agree. Stating a general
  rule first and documenting exceptions or special cases in an immediately
  following paragraph or a dedicated section such as `Shutdown` or `Error
  handling` is normal, expected documentation style; do not report that
  structure as a contradiction. Pass when an explicit exception refines a
  general statement, and fail only when the two passages cannot both be true.
  Abstain from an external claim only when available authority cannot establish
  its truth or intended meaning. Internal contradictions still fail when two
  audited spans genuinely conflict. A local cross-reference may fix scatter; it
  never fixes a contradiction.
- **Required Fields:** Use `supportingEvidence` to cite the conflicting
  authoritative or audited span.

### Terminology

#### synonym-drift

- **Check ID:** `synonym-drift`
- **Parent Axis:** `terminology`
- **Definition:** Detect multiple coextensive names for the exact same concept
  across prose without a documented reason for the variation.
- **Fail Condition:** Canonical or explicit co-reference evidence establishes
  that the competing labels name the same concept, but the prose varies the
  label without useful qualification.
- **Pass / Abstain Condition:** Pass when one label is used consistently or the
  labels intentionally identify distinct concepts. Abstain when co-reference
  or concept identity is uncertain.
- **Required Fields:** Supply `supportingEvidence` citing the canonical term's
  usage or definition and provide `canonicalTerm`.

#### term-overloading

- **Check ID:** `term-overloading`
- **Parent Axis:** `terminology`
- **Definition:** Detect a defined domain term used in prose for a different
  concept, such as using `Channel` as a transport after the document or API
  defines `Channel` as a notification channel.
- **Fail Condition:** The later usage reuses the established term for a
  meaning that conflicts with or is distinct from its canonical definition.
- **Pass / Abstain Condition:** Pass when the usages share the defined sense
  or the text explicitly distinguishes the senses. Abstain when the canonical
  definition or the later intended sense is unavailable.
- **Required Fields:** Supply `supportingEvidence` citing the canonical
  definition and provide `canonicalTerm`.

#### unqualified-generic-term

- **Check ID:** `unqualified-generic-term`
- **Parent Axis:** `terminology`
- **Definition:** Detect an unqualified generic noun, such as "provider",
  "context", or "handler", when multiple qualified variants exist in scope.
- **Fail Condition:** The reader cannot resolve which in-scope qualified
  variant the noun identifies without guessing, and the competing variants
  affect the reader's operation or decision.
- **Pass / Abstain Condition:** Pass when context unambiguously selects one
  variant or only one variant exists. Abstain when scope, identity, or reader
  impact is uncertain.
- **Required Fields:** Supply `supportingEvidence` citing the competing
  qualified variants in scope and provide the specific qualified
  `canonicalTerm`.

#### stilted-terminology

- **Check ID:** `stilted-terminology`
- **Parent Axis:** `terminology`
- **Definition:** Detect unnecessarily ornate, archaic, or obfuscated wording,
  such as "commandeer" or "exhausts" when "take" or "uses up" expresses the same
  meaning with everyday wording.
- **Fail Condition:** A simpler everyday term expresses exactly the same
  semantics and materially reduces the effort needed to understand plain
  behavior. This includes replacing an established plain term with an
  unnecessary synonym, such as using "attachment" where the surrounding prose
  uses "association", or using "retains" where "keeps" communicates the same
  behavior.
- **Pass / Abstain Condition:** Pass when the existing term is established,
  technically necessary, ordinary everyday technical English (do not flag
  natural, familiar phrasing such as "encounter", "terminate", or "ultimate
  purpose" merely because a shorter or more casual synonym exists), or the
  proposed plain wording would change timing, scope, or semantics. Do not use
  this check to require shorter prose.
- **Required Fields:** Provide `canonicalTerm` with the plain preferred wording.
  Add `supportingEvidence` only when another span establishes why the wording
  is stilted in context.

### Reader Effort

#### hidden-actor

- **Check ID:** `hidden-actor`
- **Parent Axis:** `readerEffort`
- **Definition:** Detect passive voice or nominalization that omits who performs
  a required action or obligation.
- **Fail Condition:** The caller, runtime, driver, background task, or another
  actor is responsible for behavior, but the passage leaves the reader unable
  to assign that responsibility without guessing.
- **Pass / Abstain Condition:** Pass when the actor is explicit or immaterial
  to the documented obligation. An automatic event-driven state transition,
  such as "Relocation updates the driver association when the context moves
  to a new thread", describes the consequence of an event rather than an
  unassigned obligation and passes this check. Flag only required actions or
  obligations, such as "must be flushed", "must be retried", or "is required to
  clean up", when the passage leaves genuinely ambiguous which component or
  caller must perform them. Abstain when two reader readings do not change a
  concrete decision.
- **Required Fields:** State in `readerConsequence` the competing actor
  readings and their operational consequence.

#### ambiguous-lifecycle-boundary

- **Check ID:** `ambiguous-lifecycle-boundary`
- **Parent Axis:** `readerEffort`
- **Definition:** Detect ongoing state, clone inheritance, mutation, drop,
  shutdown, or relocation behavior that omits when the state starts, freezes,
  updates, or ends, or what state or target results from a lifecycle
  transition.
- **Fail Condition:** Plausible lifecycle readings change when the operation
  observes inherited or current state, when mutation is effective, when cleanup
  occurs, or which state or target the operation uses after a transition. For
  example, stating that a relocation "updates" a handle's association without
  identifying the association that results from the relocation fails this
  check.
- **Pass / Abstain Condition:** Pass when the relevant boundary and resulting
  state or target are explicit, or when the missing detail cannot change
  reader behavior. Ordinary per-handle cloning, such as describing a handle as
  a "cloneable handle", does not by itself imply shared mutable state across
  clones. Do not report a clone-aliasing ambiguity when the document already
  describes what happens to a handle during relocation without claiming
  mutation across clones. Abstain when the passage states no lifecycle claim.
- **Required Fields:** State the competing lifecycle readings and affected
  operation in `readerConsequence`. Cite comparative lifecycle evidence when
  available.

#### scattered-reconciliation

- **Check ID:** `scattered-reconciliation`
- **Parent Axis:** `readerEffort`
- **Definition:** Detect two simultaneously true statements in distant
  sections where a local rule appears unconditional or misleading because its
  critical qualification or exception lives far away without a local
  cross-reference or inline summary.
- **Fail Condition:** A local step or rule makes an unqualified operational
  promise, such as "always succeeds", or omits a non-obvious prerequisite that
  silently breaks under a distant rule, and the local passage gives the reader
  no cue about the qualification.
- **Pass / Abstain Condition:** Stating a general rule first and documenting
  exceptions or special cases in an immediately following paragraph or a
  dedicated section such as `Shutdown` or `Error handling` is normal, expected
  documentation style; do not report that structure as scattered
  reconciliation. Pass when a local pointer or summary exposes a qualification,
  or when the statements do not affect the same reader decision. If the
  statements are genuinely irreconcilable and cannot both be true, use
  `factual-contradiction` instead.
- **Required Fields:** Supply `supportingEvidence` citing the distant
  qualification and state the resulting local decision risk in
  `readerConsequence`.

## Execution Modes

### Single-Check Mode

When the user or orchestrator requests one or more specific `checkId` values:

- evaluate only the requested checks;
- emit exactly the executed IDs in `checksRun`;
- never emit a finding for an unrequested check; and
- apply this catalog's evidence and abstention contract independently to every
  requested check.

Use a payload such as `checksRun: ["hidden-actor"]` even when `findings` is
empty.

### Full-Audit Mode

Run all eight checks independently. Emit all eight canonical IDs in `checksRun`
in the order listed in this catalog, even when `findings` is empty.

Keep root causes distinct. Deduplicate only when two checks flag the exact same
root cause. In that case, retain the check whose remedy is the smallest concrete
repair and remove the other duplicate. Do not deduplicate findings merely
because they cite the same passage or share an axis.
