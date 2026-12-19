# ss-test-audit design

## Purpose

`ss-test-audit` explains the relationship between test predicates and the applicable contracts for their test perspectives. It produces evidence for maintainers to reason about tests that overconstrain implementation details, under-specify behavior, or verify a documented promise.

The workflow distinguishes:

- a **test case**, which is one executable test or compile-time check;
- an **assertion site**, which is one source location containing a counted predicate;
- an **applicable promise**, which is authoritative wording for the tested perspective and subject scope;
- an **internal test**, which may rely on applicable external or internal authoritative documentation;
- an **external test**, which may rely only on applicable external authoritative documentation; and
- a **classification**, which records how one assertion relates to available promises.

## User-visible behavior

The skill audits one repository and any selected set of existing file or directory scopes. Scope paths limit test and assertion inventory. A Git-diff audit resolves immutable base/head endpoints from local refs or exact commits, indexes repository-wide head evidence, and limits live inventory to complete tests touched by exact edits. GitHub and Azure DevOps pull requests resolve provider source and target commits into this same workflow. Branch-only mode can use a reliable configured integration upstream or one distinct ancestor branch; ambiguous stacked ancestry requires an explicit base. Exact edited lines include test declarations and attributes; diff context does not select a test. Old-side spans select surviving tests for deletion-only edits, while wholly deleted tests remain separately identified provenance rather than live inventory. Pure file renames select no tests. An edit in one shared test helper selects that helper's assertion sites once without expanding inventory to unchanged callers. The search index covers repository-wide text under the normal traversal exclusions, so narrow test scopes retain access to applicable external and internal contracts. The index also includes the files discovered in explicit scopes so their assertions retain source provenance. The tool preserves a source snapshot, source revision, file hashes, line locations, source expressions, selection provenance, and search index on disk. Every assertion batch contains at most 25 sites and can contain fewer to fit the byte budget. Each accepted judgment remains resumable and bound to the exact snapshot.

When the coordinator delegates evidence or classification work, the native
utility materializes the immutable assignment from active audit state with
`stateDir`, `auditId`, `batchPath`, `batchFingerprint`, `displayPath`,
`contractProfilePath`, `submissionOutputPath`, `skillRoot`, `executable`, and
explicit `authority`, and the worker parses it directly. Unavoidable
LLM-authored inputs, such as contract profiles, inventory corrections, and
classification submissions, are validated once at deterministic ingestion.
Native code derives audit identity, source revision, schema versions, evidence
certainty, candidate disposition, and other immutable correlation fields
instead of requiring the agent to echo them.
The dispatch prompt carries only bounded identifiers and paths. An
`evidenceOnly` assignment cannot classify assertions or write semantic
judgments. Only a `semanticClassification` assignment may submit
classifications. Inline assertion, evidence, contract, or selection lists
never substitute for the file-backed batch.

The final trace contains exactly one classification row for each inventoried assertion. The test inventory contains every inventoried test and links direct and shared assertion IDs. Tests that execute smoke behavior without a counted predicate remain visible. Rustdoc inline examples remain API-documentation evidence in the search index and never create test or assertion rows, regardless of their Rustdoc execution flags.

Each test receives an agent-resolved `internal`, `external`, or `unresolved`
perspective for each applicable subject. Native batch hints may classify Rust
source-tree and compile-time tests as `internal`, separate Rust test and
benchmark locations as `external`, and other or ambiguous locations as
`unresolved`, with a basis. The bounded hint list can be truncated and is not
the complete set of semantically applicable subjects. These are hints, not the
authority: the agent confirms or changes them using the tested operation,
platform conventions, and project/repository context. The tested operation determines
the applicable subject; a test directory, assertion path, or diff-pruned caller
set cannot make
the subject internal. Subject scopes and tests both have scope. Subject scopes
are declared by `id` and governed `pathPrefix`; an
ancestor scope applies to child subject paths. Classification rows carry
`testPerspectives`; each `{ testId, subjectScopeId, perspective }` record
selects one semantically tested subject from the tested operation for an
effective caller. Every effective caller must have at least one record naming a
known subject. When bounded hint
generation is truncated, the native batch clears the optional hint list and
sets `testPerspectiveHintsTruncated`. A shared assertion keeps one semantic
row, but each caller receives an independent perspective.
Batch displays expose each emitted caller-subject hint, its basis, and
whether the hint list was truncated. Classification
JSON and `details.json` retain the submitted perspective records. Markdown
details and the offline viewer render the caller, subject, and submitted
perspective. Native hint generation does not replace the agent's semantic
decision.

The final report separates structural coverage from semantic review. A
profile-backed evidence-free sample receives a bounded counterexample review
queue. A native sample review file must cover every selected assertion and bind
to the accepted judgment journal before the final receipt permits a response.
Native code retains that record with audit state and embeds it in reports;
comparisons require the same semantic completion evidence. Path-predicted and templated judgments
remain blockers that require a fresh semantic pass; review attestation cannot
waive them. Ordinary legitimate undocumented judgments remain unchanged while
their missing premise and inspected authorities stay explicit.

Persisted audit state and inventory use schema version 16 with judgment rubric
version 5. Persisted classification records use schema version 4; candidate
review pages use schema version 2; reports and comparisons use schema versions
10 and 7. Persisted contract profiles use schema version 3. Initialization requires an explicit contract-authority profile that
names the public interface, audience, supported entry points, internal surfaces,
subject scopes, accepted and rejected source authority, and unresolved policy. The profile has
an identity separate from the repository content and evidence digests, so
comparisons can distinguish policy drift from source drift. Initialization can
apply exact, revision-bound source-site corrections when syntax cannot prove
whether an `expect` extracts a fixture or a source candidate injects a fault.
Every correction identifies fixture setup, fault injection, or cleanup and
records the excluded disposition. The immutable corrected inventory retains
the original assertion identifier, source location, expression, file digest, and
reason, and emits a diagnostic so excluded sites remain explainable. Corrections
cannot mutate an already published snapshot. Native readers reject incompatible
state rather than interpreting or migrating it.

Authority rules name the interface and `behavioralDesign`, `implementation`,
`cliHelp`, or `schema` purpose. Each also declares `documentationScope` as `external` or
`internal` and applicable `subjectScopeIds`. A rule's evidence path is distinct
from its governed subject root. Assertion location cannot select authority.
`implementation` authority can govern internal tests but is ineligible for
external tests. `schema` authority governs exact JSON, YAML, and TOML format
requirements from source-line evidence according to its documentation scope.
Rust public item and module prose is indexed separately as `rustPublicItemDoc`
and `rustModuleDoc`; private item and module prose remains `rustItemDoc` and
`rustPrivateModuleDoc`, while unresolved module reachability remains
`rustReachabilityUnresolvedDoc`. Native reachability is established
conservatively: only supported structural relationships promote documentation
to an externally authoritative role, and unresolved reachability cannot govern
external callers. See [Rust reachability indexing](implementation.md#rust-reachability-indexing)
for the supported mechanics. Known private inline module documentation is
internal-normative. Private
behavioral-design documentation can govern internal perspectives only when both its
documentation scope and subject scope are applicable. External documentation can govern either perspective. A CLI
profile
can bind captured or checked-in help text to an exact command, build provenance,
snapshot path, and limitations. Native initialization indexes that declaration
without executing audited code. Help establishes the public help surface, not
runtime parser behavior.

Evidence validation applies across all effective callers and applicable
subjects for each independently documented fact. `Documented` evidence is
eligible only if every external caller–subject pair has admissible
external-scope evidence for that fact; internal callers may use admissible
external or internal evidence. If any perspective remains `unresolved`, the judgment stays
ambiguous and uses the existing clarification or undecidable workflow. A
private source never becomes external authority merely because an external
test calls through the implementation.

Final output has two matched presentation levels. The summary level is
`summary.json` plus `summary.md`, with stable identity, coverage, classification,
rate, clarification, gap, and diagnostic fields. The detail level is `details.json` plus
`details.md`, with matching assertion-trace, test-inventory, and diagnostic
sections. `details.json` is the canonical machine-readable row detail;
`summary.json` is the aggregate report. A paired self-contained `index.html`
provides the offline source, recorded evidence, and separately submitted
clarification responses alongside those reports.

The skill requests one initial assertion batch, then uses one combined command to record each completed batch and export the next one. A pretty-printed contract profile uses at most half of the batch byte budget, leaving capacity for the batch envelope and at least one assertion. Initialization rejects larger profiles rather than publishing an audit that cannot export a bounded batch. Related evidence queries can share one command. Read-only operations remain
bound to the immutable snapshot. Commands that accept judgments or emit final
reports verify the current working tree for working-tree audits and retained
immutable head bytes for pinned Git-diff audits.

The compact submission record contains only agent-owned semantic rows and
snapshot evidence handles. Native code binds those rows to the current batch,
resolves exact citations, and records the judgments before exporting the next batch.
Rows declare predicate-based judgment provenance; transport does not assign
labels. Non-documented labels record the inspected authority rules and the
missing applicable premise. Reuse is
an explicit row shape requiring confirmed equivalence, replacement citations,
and caller attribution. Batch display and final report counts make ordinary
workflow completion independent of PowerShell JSON projection.

The judgment workflow exposes complete bounded owner context and snapshot-bound
evidence ranges. Native caller evidence distinguishes direct, imported, and
qualified calls from unresolved candidates; only effective callers enter caller
IDs. Search records retain their structural source role and owner without treating
that metadata as semantic authority. Final reports surface correction and
consistency diagnostics, while the `compare` command evaluates completed runs
by contract-profile, authority, denominator, claim, observation, caller, and
test-gap drift without choosing either as ground truth.

Using the [classification boundaries](#classification-boundaries), the
Markdown report shows per-module totals and percentages for:

- `No explicitly documented promise = no Documented label`;
- `No applicable contract check = only Incidental or IntentionalIncidental labels`.

The rates are descriptive audit measurements, not quality scores. Label counts
overlap and may sum to more than the assertion count. `No explicitly documented
promise` excludes a site when it has a `Documented` label. `No applicable contract
check` applies only when every label is incidental.

## Offline viewer behavior

The `index.html` viewer runs directly from `file://` without a live checkout.
It supplies a filterable scoped source tree, line-numbered syntax-highlighted
source, and recorded analysis. The tree hides files without tests or assertions
until `Show all files` is selected. Classification checkboxes match any selected
label, and pane boundaries support pointer and keyboard resizing. The viewer
preserves zero-check tests, multiple sites on one line, exact cited passages
outside the scope, and browser back navigation. Unmarked source does not carry
a review or coverage meaning, and absent reasoning remains absent. Opening a
file from the source tree selects its first rendered test or filtered assertion
marker. A border click does not resize the pane until the pointer moves.

The left pane separates `Explore` from the single editable `Clarify` surface.
Recorded clarification requests have a prominent open/answered list. Responses
remain separate from the audit journal, persist locally when the browser
permits file-page storage, and fall back to memory with visible status. Open
viewer instances do not synchronize clarification drafts with each other; a
save from a stale view can replace drafts another view saved. The viewer mounts
each site response editor when its details control first opens, while its
summary still reports whether a draft exists. Export downloads compact
Markdown containing only answered requests, with the original request, source
file and line references, and the corresponding group or site response.
Typing updates the active editor immediately; the viewer delays full count
recalculation and report-local storage writes until the user pauses or finishes
editing. It writes any pending draft when the page becomes hidden or closes.
Export uses the current in-memory response even before an idle save completes.
Export preserves every distinct original request verbatim and associates each
with the references where that request occurred, while identical requests share
one entry for their common response. It preserves nonblank response text
verbatim, including leading indentation.
Repeated questions are grouped by governing answer while group-level question
counts remain distinct from the original request count. Export invalidation is
visible after any draft change. A group editor contains only its explicit
group draft. When every member has an individual response, the viewer disables
the group editor and explains that the user must clear a site response before
a group response can apply. Environmental uncertainty remains separate from
maintainer-actionable clarification groups.

Group identity is agent-authored semantic evidence, audit-scoped, and explicit;
the workflow never infers a group from domain keywords or package names. New
rows carry the identity in `clarificationGroup`, and each batch display lists
previously registered groups from the journal (JSON-encoded and bounded to a
display byte budget) so later batches can reuse exact definitions. Every
`Implicit` row requires an open clarification `reviewReason` (`Documentation
clarification:` or `Undecidable with available evidence:`); resolved
non-`Implicit` rows may additionally carry `Documentation alignment:` notes.
Final reports surface clarification request,
group, and undecidable counts and emit a `high`-priority
`missingClarificationRequests` diagnostic whenever an audit records zero open
clarification requests despite having `Implicit` rows or unresolved contract
profile items. Compatible reports with eligible
ungrouped `Documentation clarification:` rows can receive an exact audit-bound
presentation overlay. Without either source, the viewer groups only
byte-for-byte identical original request text.

## Classification boundaries

`Documented` requires exact perspective- and subject-scoped authoritative
wording supporting one checked fact.
`Implicit` records a plausible guarantee inferred from applicable public or
internal shape, names, or conventions without wording for that fact.
`Incidental` identifies an observation of private mechanics, private fixture
state, or permitted behavior for which no applicable promise exists.
`IntentionalIncidental` identifies the same private relationship when
an exact nearby test comment explicitly declares that dependency. One
assertion carries a distinct label record for each independently observed fact.
Setup-only candidates that merely arrange fixtures are excluded before any
classification receives an evidence label.

External observability alone does not create an external promise. A private
implementation comment alone does not create authority. Authoritative internal
documentation can govern internal tests, but not external callers. Ambiguous
evidence remains ambiguous rather than receiving a fabricated citation.

Logical entailment alone does not create another label. Multiple labels
require independently constrained facts, and each record carries its own
observed fact, rationale, and evidence. An exact equality to one member of a
permitted output family observes that member; it does not gain a `Documented`
label merely because the chosen output happens to satisfy a broader public
property. Apply
this distinction consistently to repeated source copies of the same policy.

Profile-backed `Documented` labels name a decisive verbatim clause
from an admissible normative citation and describe the strength of the source
predicate. Public examples, including Rustdoc inline examples, and
implementation source are illustrative and cannot supply that decisive clause
by themselves.
Weak substring, presence, or unconstrained observations also name a
contract-relevant alternative that would still pass. This separates what a
passing test proves from why conforming behavior should pass.

The same public fact keeps the same classification across assertion
directories when its predicate and governing clause remain equivalent. A
private detail adjacent to that fact can receive its own `Incidental` label,
but test ownership or a private crate location does not by itself determine
the label. Non-documented labels preserve the inspected authority and missing
premise instead of substituting the assertion path for semantic evidence.

## Language coverage

Rust uses the repository's Rust syntax parser for test attributes, functions, assertion macros, panic expectations, static assertions, and unexpected-branch failures. Direct calls to recognized panic-expectation helpers count as one site while deliberately triggered panics inside the helper argument do not. Production compile-time invariants and defensive failure branches remain out of the test inventory unless native syntax establishes a test-owned owner. Test-owned mock argument predicates and explicit call-count constraints enter the inventory separately from unconditional return setup. Rejected Rust file syntax receives an explicit line-pattern fallback diagnostic. The fallback ignores Rustdoc documentation lines so malformed surrounding code cannot turn inline examples into test records.

Rustdoc fences remain exact searchable API-documentation ranges under
`rustExample` or `rustPublicExample`. The scanner does not parse their execution
flags or bodies as test code. Their assertions, panic expectations, compile-only
checks, ignored status, and parse validity therefore do not affect inventory,
denominators, diagnostics, or independent marker counts.
Standalone `unwrap_err` and `expect_err` statements in test-owned source enter
the assertion inventory once. A simple named extraction followed immediately
by `drop` or `std::mem::drop` is equally a rejection observation and counts at
the extraction call. The scanner treats extraction consumed by another
predicate as setup for that predicate rather than duplicating it. Batch cards
retain bounded preceding rejection lines even when setup did not enter the
inventory.

Rust static-assertion macros include size-equality checks. A call into an empty
generic helper with trait bounds counts at that call as a compile-time check.
Test-context `expect` calls on fallible API values are exported as
`fallibleValueCheck` candidates for semantic judgment, while common fixture and
synchronization access patterns remain excluded. `Some(...)`-backed local option
holders remain fixture access through `Rc`/`Arc` clones and interior-mutable
borrows; API values are still retained inside callbacks when their origin is not
that fixture holder. Configuration attributes on compile-time assertions remain
visible as scan diagnostics.

C#, Java, JavaScript, TypeScript, Python, Go, Kotlin, and PowerShell use narrow language-specific text patterns and diagnostics. Other indexed source languages remain searchable but do not claim test or assertion coverage. Native diagnostics and an independent repository test-list command define the reachable coverage boundary.

Default traversal skips generated and tool-state directories and does not follow symbolic links. A caller can select a normally excluded directory as an explicit scope, except for Git administrative data. The tool rejects a symbolic link as the scope and reports nested link omissions so an audit cannot silently treat a skipped branch as covered.

Caller discovery records AST-visible direct calls rather than same-name text matches. It does not assign method calls, trait callbacks, comments, or declarations to a shared helper. A test-owned callback assertion may therefore have no native caller; the reviewing agent confirms or explains that relationship in the classification record.
