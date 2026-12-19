# ss-test-audit implementation

## Ownership boundary

The `ss-ai-test-audit` Rust package owns deterministic source discovery, parser-backed inventory, line indexing, state validation, bounded batch export, classification record validation, source freshness, and final aggregation. The `ss-ai` executable exposes those operations under `test-audit`.

The skill agent owns semantic evidence selection, the actual outcome
description, independently observed label facts, label rationale,
shared-caller confirmation, and presentation. Native code never infers
`Documented`, `Implicit`, `Incidental`, or `IntentionalIncidental` from keywords.
Native context exports bounded hints for caller-subject pairs plus their
bases. The Rust hint uses source-tree and compile-time conventions for
`internal`, separate test and benchmark locations for `external`, and
`unresolved` otherwise. The batch reports `testPerspectiveHintsTruncated`
when optional hints are omitted; the native implementation checks this bound
before allocating the caller/subject product. The agent reviews available path-derived hints against the
tested operation and repository/project context, then submits one perspective
record per effective caller and semantically applicable subject, including
pairs omitted by bounded hints. Native code validates the records and must not
treat a hint as automatically authoritative or require that a subject match the
assertion file path.

Runtime worker assignments are file-backed native records. The
`ss-ai-test-audit` assignment module validates the active audit state, batch
identity, contract-profile digest, skill entry point, authority, and output
aliases before `prepare-assignment` atomically publishes the envelope. Native
batch and display paths, the contract profile, optional submission target,
state directory, immutable batch fingerprint, skill root, and executable path
form the complete transport payload. The coordinator validates optional
source-keyed selections separately. The command receipt supplies the exact
assignment path and SHA-256 digest; the coordinator includes that digest with
the expected audit ID, batch fingerprint, and worker authority in the trusted
bootstrap. The worker directly deserializes the current assignment version,
checks the digest and each identity value, and then consumes the named paths
without JSON-schema re-validation.
Native `revalidation-selection` files pass through `validate-workflow-input`
before dispatch, which binds the finding bytes, capture, selection identity,
and distinct finding IDs to one freshness pass.
The worker rejects inline collections when those paths define the input and
enforces `evidenceOnly` or `semanticClassification` from the assignment.
Classification submission remains unavailable to evidence-only workers, and
their native assignment stores a null submission target.

## State flow

```text
repository + scopes -> inventory + search index -> initial batch

initial batch
  |-- report (empty) -----------------------------> publish final reports
  `-- continue --> judge evidence --> submit
                        ^              |-- next batch (continue)
                        `--------------'  `-- report (exhausted)
                                                   |
                                                   v
                                           publish final reports
```

The inventory, source file digests, and search index bind each batch to one audit ID and snapshot digest. Initialization binds every successful reachability-analysis read to the exact bytes later indexed. When indexing a file used to determine which Rust modules are reachable, initialization aborts rather than skipping it if the file cannot be reread, disappears, its bytes change, or the bytes are not indexable text. It validates and assembles any replayed classification journal before publication, then publishes the state record last so readers cannot treat a partially initialized directory as ready. Every later read verifies the persisted state and index digests. Ordinary audits rehash current source before mutations; pinned audits verify retained immutable head text instead, so a later checkout switch cannot change the audited content.

Audit state and inventory use schema version 16 and judgment rubric version 5.
Classification inputs use schema version 4, while reports and comparisons use
schema versions 10 and 7. Contract profiles use schema version 3. A
contract profile is part of snapshot identity but not the source evidence
content digest. Native citation resolution chooses the most specific matching
authority rule from that profile and binds its identifier into each citation.
The profile parser accepts only source roles produced by the evidence index and
initialization requires every declared authority rule to match at least one
indexed path and role. The initialization receipt exports that closed role
vocabulary for profile construction.
Batch displays include each authority's interface, purpose, documentation
scope, applicable subject-scope IDs, and test-perspective hints with their
`basis`. CLI profiles
also include the exact evidence path, command, capture mode, build provenance,
and limitations so semantic workers do not infer those properties from
structural roles.

## Rust reachability indexing

Contract authority rules validate their interface, purpose,
`documentationScope`, and `subjectScopeIds` against required
`subjectScopes`. A subject scope's `id` names a governed root and its
`pathPrefix` establishes hierarchical applicability to child subject paths.
The authority evidence `pathPrefix` remains distinct from that governed root.
The supported purposes include `schema`, whose eligible evidence is JSON, YAML,
or TOML `sourceLine` content. The index distinguishes public Rust item and module prose as
`rustPublicItemDoc` and `rustModuleDoc`, and retains private item and module
prose as `rustItemDoc` and `rustPrivateModuleDoc`; unresolved module
reachability uses `rustReachabilityUnresolvedDoc`. Public reachability
classification is conservative and bounded across supported structural cases:
public ancestry, attributes, conventional directly declared public modules,
named re-exports, public fields and variants, and exact inherent-method
receiver matching. Crate roots must follow the conventional source-root shape
and nested crates require their ancestor manifest; direct `#[path]` and actual
path-bearing `cfg_attr` arguments remain unresolved and prevent conventional
promotion. The parser recognizes structured nested attributes rather than
matching the feature name text. It is not a complete Rust module, macro, feature, or
re-export resolver; unsupported relationships remain unresolved. Known private inline
module docs receive `rustPrivateModuleDoc` and can be internal-normative.
Out-of-line module docs whose reachability remains unresolved receive
`rustReachabilityUnresolvedDoc`. Crate roots and nested module paths are
resolved conservatively, and unreachable re-exports do not make private
modules public. Inventory scans one file at a time rather than retaining the
whole checkout in memory.
Internal `behavioralDesign` documents are admissible only for internal
perspectives with matching internal documentation scope and subject scope.
CLI help
metadata binds one indexed snapshot path, exact command, build provenance,
capture kind, and explicit limitations to a matching `cliHelp` rule. Native
code indexes the snapshot text and never launches audited code. Citation
validation permits a CLI-help decisive clause only for a `helpSurface` claim;
runtime behavior continues to require behavioral authority.

Every assertion submission resolves the agent's subject analysis, with
available native `testPerspectiveHints` as optional context, into
`testPerspectives: [{ testId, subjectScopeId, perspective }]`. Native
`testPerspectiveHints` include the corresponding decision `basis`; the
submission accepts the perspective records, not the hint basis. The agent
establishes each perspective from how the tested operation exercises its
subject; native hints cannot make that semantic judgment. Each classification first supplies the semantically selected
subject IDs directly in `testPerspectives[].subjectScopeId`. Each effective
caller has at least one record, and the agent supplies records for every subject
semantically tested by that caller. Derive those subjects from the operation
rather than from its directory or assertion path. Diff-pruned callers
are not evidence of internal-only use. Shared
assertions do not inherit the perspective of one caller into another.
For every independently documented fact in a `Documented` label, native
citation validation checks every caller–subject pair: each external perspective
requires admissible external-scope evidence for that subject, while internal
perspectives accept admissible external or internal evidence. `unresolved` is valid only with an ambiguous,
non-confirmed judgment and an existing clarification or undecidable review
reason. Native validation checks the submitted caller and subject references,
record coverage, and unresolved-perspective rules, then applies citation
eligibility using those submitted perspectives. It rejects a `Documented`
label when a required caller–subject pair lacks decisive eligible evidence.
It does not independently verify the semantic perspective against the tested
operation.

For profile-backed `Documented` labels, citation validation uses one authority
policy throughout. After validating citation integrity and the exact clause, it
computes the citation's purpose and evidence facts once. The complete
caller–subject evaluation then decides eligibility: behavioral and
implementation purposes require a qualifying role and applicable
documentation scope, schema purposes require the eligible format and role,
and CLI-help purposes require the declared help claim and evidence path.
Rejection diagnostics derive from this evaluation rather than applying a
second broad authority decision.
A proven `Some(...)` fixture
holder receives an assertion identifier while scanning, then leaves the
effective inventory after all source IDs are assigned. This keeps identifiers
for later sites stable without including fixture extraction in denominators.
Rc/Arc clones and borrow guards retain the holder marker; an independently
initialized API `Option` remains a candidate.

For syntax that cannot reliably classify fixture ownership, initialization can
consume one strict correction request. Native code requires the exact repository
revision, path, line range, and scanner expression to match exactly one source
site before exclusion. The corrected inventory persists the original assertion
ID, column, expression, file digest, candidate role, excluded disposition, and
reason and adds an
`inventoryCorrection` diagnostic. Corrections apply before the inventory digest
and audit identity are computed. Existing snapshots cannot be edited in place.

Ref-based initialization resolves the head commit locally, then uses a configured
integration upstream when it is not the same branch mirror, or infers one
distinct ancestor branch. It treats same-name remote-tracking refs as mirrors
and rejects multiple ancestor tips as ambiguous instead of guessing a default
branch. Explicit `exact` comparison uses the selected base directly; `merge-base`
comparison resolves the common ancestor first. GitHub and Azure DevOps URL
resolution is skill-owned provider mapping that returns exact source/target
commits for this same native path. ADO mapping uses the last merge source and
target commits, not the generated merge commit.

For a pinned audit, native initialization reads every evidence file from the
resolved head commit and scans only files with exact old- or new-side edits for
test declarations. The shared Git parser returns changed line numbers without
diff-context lines. Native selection intersects those numbers with complete test
and helper owner spans, maps old-side deletion matches to same-name live head
tests, and records wholly deleted tests separately. It filters tests, assertions,
caller links, and corrections before candidate review and does not reconstruct a
second scope in later stages. A changed helper assertion remains one source
site with no expansion to unchanged callers. Selection provenance and complete
head source text are part of snapshot identity and remain available to resume
and corrected reinitialization.

Read-only `search`, `review-candidates`, and `next-batch` verify the persisted
snapshot files without rehashing every audited source. Mutating `reinitialize`,
`record-batch`, and `advance` operations and final `report` generation rehash
source files; mutation commands check again immediately before writing. This
avoids repeated repository traversal while retaining a fresh source boundary
for durable judgments and publication.

## Classification ingestion

The agent writes one strict batch with the active audit ID and snapshot digest. Native validation rejects unknown or repeated assertion IDs and requires category-specific fields per label. Citations must select the exact indexed source range, including its path and start and end lines, and the excerpt must come from that range. A `Documented` label requires confirmed authoritative citations eligible for
every effective caller and applicable subject. `Implicit` requires ambiguous
evidence and an open clarification `reviewReason` (`Documentation
clarification:` or `Undecidable with available evidence:` followed by nonblank
detail); any supplied `reviewReason` on resolved non-`Implicit` labels must
start with one of those prefixes or `Documentation alignment:` followed by
nonblank detail. Any unresolved perspective requires this same ambiguous
review path. Incidental labels require an explicit undocumented-mechanics
explanation. `IntentionalIncidental` additionally requires an exact nearby
test comment citation from the assertion source file.

Every label carries an observation-strength record. Profile-backed
`Documented` labels bind decisive
clauses to admissible cited ranges; all `Documented` labels bind their clause
to an exact cited range and a
passing counterexample for weak observations. A fallible-value or
unexpected-branch candidate that remains active must carry an included
observation role. Setup-only, fault-injection, and cleanup-only candidates do not observe a fact
and can enter the denominator only through a revision-bound inventory correction.

The `advance` operation records the batch and exports the next batch
using one validated state load. `next-batch` exports the first assertion batch
after candidate review (and any `reinitialize`), and separate `record-batch`
and `next-batch` commands remain available for recovery and intermediate
inspection. Replaying
an identical classification is idempotent, including after the record succeeds
but next-batch output publication fails. Every pre-batch (`initialize`,
`review-candidates`, `reinitialize`) and batch transition emits top-level
`nextAction` and `finalResponseAllowed: false`; `review-candidates` paginates
ambiguity candidates in bounded pages (`--offset`, `--count`, capped at 25) so
large repositories never overflow a single tool output.

The primary agent-facing `submit` operation resolves compact semantic rows and
evidence handles into the same canonical classification batch, then delegates
to the advance sequence. The journal write is the durable commit point.
Compact rows carry `judgmentBasis`, inspected authority rule IDs, and the
missing premise for non-documented conclusions. These fields preserve semantic
provenance without allowing the transport layer to assign labels.
Evidence handles contain a snapshot prefix and
exact index position, so native code resolves citations without accepting
caller-supplied path/line pairs. Reuse requires an explicit source row and equivalence confirmation. Native code
replaces, rather than inherits, target-specific citations and caller IDs. The
source review reason and clarification group travel with the reused
classification when equivalence preserves the same maintainer request. An
explicit override must still describe that equivalent request rather than
introduce an unrelated clarification intent.

Search accepts repeated independent queries and evaluates them from one index
load. Search records retain complete bounded documentation paragraphs or list
items, source ranges, owners, and structural source roles. Marker-only ranges
do not enter the index. Matching and citation resolution use complete range
text. Agent-facing search output uses a bounded preview with an explicit
`previewTruncated` flag; the `evidence` command returns the complete immutable
range for one exact handle. The assertion `context` command returns the complete
bounded owner source, nested assertion identifiers, native and unresolved caller
spans, local binding candidates, and lexical evidence candidates. These
candidate fields are evidence-navigation hints, not semantic authority. Query
count, per-query result count, and batch sizes remain bounded.

Batch export writes a machine record and a bounded text display under retained
file transactions, outside the report publication area. The batch display
includes any `clarificationGroup` definitions already accepted in the journal
so later batches can reuse exact group IDs, questions, and rationales. Report
results include no-assertion, incidental-only, unlinked-assertion, clarification
request/group/undecidable, and diagnostic counts so completion does not require
loading the complete trace. Consistency diagnostics emit a `high`-priority
`missingClarificationRequests` entry when zero open clarification requests exist
alongside `Implicit` rows or non-empty `contractProfile.unresolved` items. The report publishes `details.json` as the canonical
machine-readable assertion trace and test inventory, paired with aggregate
`summary.json`. Each report writes `index.html`, `details.json`, `details.md`,
`summary.md`, and `summary.json` once into a fresh
`reports/generation-N/` directory under the exclusive `reports/publication`
lock. After a final source-snapshot check, the generation manifest records
schema version 1, the generation identity, completion state, and the SHA-256
digest of every artifact. The utility publishes this `manifest.json` through a
file transaction, then writes `reports/latest.json` last with schema version 1,
the generation directory, and the exact manifest digest. Readers use
`reports/latest.json` as the sole committed-report authority. Failed or
uncommitted generation directories remain inert and never replace or remove
earlier results; the next publication allocates the next generation number.
Report publication never renames or deletes a directory under session state.
The viewer in each generation uses `index.html`. Its renderer
embeds complete source only for files selected by the audited scope and uses
the classification citations for exact out-of-scope passages. File hashes bind
the embedded source to the immutable inventory. The renderer verifies the
exact bytes read for the HTML payload, and final source validation rechecks the
checkout before publication. The browser template serializes untrusted data as escaped
JSON and assigns all source, path, Markdown, and reasoning values through text
nodes. It performs no network requests and does not synthesize missing semantic
fields. Clarification drafts use a deterministic fingerprint of the complete embedded
report data, including classification, request membership, scoped source, and
any grouping overlay. Regenerated reports with changed content receive a fresh
key even when assertion IDs and audit identity are reused; the viewer never
falls back to an earlier audit/snapshot key. The viewer probes storage before
reading drafts and falls back to an in-memory map if the browser rejects access.
Drafts are view-local snapshots; the viewer does not synchronize simultaneously
open views, so a stale view can replace the report-wide draft map saved by
another view.
The viewer keeps sparse drafts in memory and updates the active editor without
rebuilding clarification DOM. One shared idle timer coalesces persistence and
answered-count publication across every editor. Editing-end and export actions
publish immediately; `pagehide` and a hidden document flush pending durability
and republish current count labels. Browser storage still receives the
existing report-scoped map under the same key. A failed write disables that
page's storage but retains the complete in-memory draft map for continued
editing and export. Immutable group membership and draft keys are cached so
large reports do not rescan all groups for each response lookup.
Clarification cards use column flex layout with isolated layout containment.
Site response textareas mount on the first opening of their details control, so
closed clarification cards do not participate in editor input layout. Text and
class updates occur only when the represented answered state changes.
File-tree clicks select the lowest rendered test or filter-matched assertion
line. Splitters capture pointers on press but resize only from pointer movement.
Export builds pure answered-entry records from explicit group drafts and
non-empty site overrides, formats them with source references into a compact
Markdown Blob, and never writes to classifications or audit state. Selection
uses trimming only to test whether a draft is nonblank; exported response text
remains untouched. Group entries retain each distinct original `reviewReason`
and its references in first-seen order, including references with formatting
characters. Content-aware fences and inline-code delimiters keep request,
reference, and response text separate from the generated Markdown structure.
Repeated actionable requests can share one audited group identity across
batches. Native validation keeps one question and rationale for that ID, so
later rows cannot silently change its meaning. Compatible reports with eligible
ungrouped `Documentation clarification:` rows use an optional audit/snapshot-bound
overlay keyed to exact assertion IDs. Without either input, presentation falls
back to exact original request text only.
Each actionable group exports one inherited-response entry plus one entry for
each site override; it omits inherited sites when the group has no explicit
answer and omits every unanswered entry. The group editor never displays a
site override as group text. It becomes disabled while all members have
individual overrides and becomes available when any site lacks an override.
Site-only entries export independently when answered. Counts report answered
question groups separately from the original request count. Environmental
`Undecidable` notes remain individual records, and review notes that begin with
`Documentation alignment:` do not enter the clarification queue.

The `render-viewer` command extracts only the inert JSON payload from an
existing compatible self-contained viewer and writes that payload into the
current template. It does not reread source files, reinterpret classifications,
or migrate audit state. This refreshes presentation for immutable reports while
preserving their report identity and evidence bytes.

The template starts desktop panes at approximately equal widths and lets the
narrow layout give `Clarify` the available width.

The Rust visitor reconciles declarations and direct calls resolvable within
one parsed file after visiting it, so declaration order does not matter. A
conservative cross-file pass then resolves explicit crate imports, aliases,
crate reexports, and module-qualified calls to unique helper definitions and
records each source span. These routes establish native callers across file
boundaries without using name similarity. Ambiguous, unresolved, or indirect
paths remain visible as candidates rather than effective callers. The scanner
does not treat matching names in source text as evidence that a test calls a
helper. The agent can confirm indirect
callers discovered through callbacks, traits, registration, or dynamic paths.
A shared assertion without effective callers requires a reason. The visitor
excludes test-owned `Drop` method
panic sites that can drive an expected unwind, not ordinary functions named
`drop`. Other callback assertions remain visible for agent attribution.
Recognized `assert_panics` calls become one panic expectation; the visitor
suppresses panic macros evaluated inside that expected-unwind argument.

`assert_eq_size` macros use the same compile-time path as trait assertions. A
prepass identifies empty functions whose generic type parameters have trait
bounds; direct calls from test-context code count at the enforcing invocation.
The parser emits test-context `expect` method calls as `fallibleValueCheck`
sites after excluding common lock, join, pointer, ownership, and fixture
accessors. Synchronization access resolves from explicit standard-library
constructors, typed parameters and fields of the current impl, including
multiline method chains. Test-created `Some(...)` option holders are tracked through `Rc`/`Arc`
clones and `RefCell` borrow guards without suppressing separately constructed
API values inside the same callback. Contiguous cfg attributes on compile-time sites become
`conditionalAssertion` diagnostics, preserving branch provenance. Inclusion
gates inherit from enclosing modules, tests, and owner attributes. `cfg_attr`
is included only when it applies a nested `cfg`; instrumentation-only
attributes do not become inclusion diagnostics.

Compile-time assertions without a test-owned owner remain production constraints
and do not create assertion or synthetic compile-test records. Integration
targets and `cfg(test)` modules establish test ownership. Mock expectation
chains contribute `mockArgumentCheck` rows for `.withf(...)` predicates and
`mockCallCount` rows for explicit `.times(...)` constraints; `.return_const(...)`
and similar setup methods remain non-predicate setup. A semicolon-terminated
test-owned `unwrap_err()` or `expect_err(...)` contributes one
`fallibleErrorCheck`. The same applies when a simple local receives the result
and the immediately following statement discards that exact binding with
`drop` or `std::mem::drop`. Extraction assigned for a later assertion is not
duplicated. Batch cards export bounded preceding rejection lines from the same
test owner so semantic classification does not depend on whether setup entered
the inventory.
Assertions inside test-owned trait implementations carry a
`testTraitCallback` marker so batch review can distinguish failure stimulus
from an independently meaningful callback constraint before semantic
classification. Inventory remains unchanged until the reviewer confirms an
included observation or reinitializes with a fixture/callback correction.

## Count semantics

The inventory counts source sites, not runtime loop iterations or repeated trait names in one macro. Rust `#[should_panic]` counts at the expectation attribute, not at the deliberately triggered panic. Ordinary `unwrap` calls remain setup rather than predicates. Selected test-context `expect` calls that extract API values count as heuristic `fallibleValueCheck` sites; common fixture and synchronization accessors remain excluded.

Rustdoc fences never enter test or assertion inventory. The evidence index still
retains each complete fence as `rustExample` or `rustPublicExample`, including
examples marked ignored, no-run, compile-only, or panic-expected. That
documentation can inform semantic analysis, but its code is not parsed as test
syntax and its marker lines do not enter independent test cross-check counts.
The heuristic fallback applies the same exclusion when unrelated Rust syntax
prevents parser-backed scanning.

The report computes assertion-site rates over classified rows and preserves test inventory entries independently. Smoke tests and other real tests without predicates remain visible.

Final reports add nonmutating consistency diagnostics for rationale reuse across
different predicates, identical predicates with different labels, broad or
conflicting citation reuse. Summary and detail
records carry tool and rubric versions, source and index digests, correction
counts, and these diagnostics. The native `compare` command uses source
provenance rather than audit-local IDs to report classification transitions,
contract-profile and authority-rule drift, active/corrected denominator
membership, decisive-clause and observation-strength drift, effective
caller-set drift, and test-gap membership between complete runs. Its prioritized
review queue treats policy and denominator questions before downstream labels.
`authorityPolicyDifferences` normalizes each side by repository path and source
roles, exposing additions, removals, and admissibility or scope changes before
profiles are compared by semantic citation transitions.

Profile-backed reports sample evidence-free rows into a bounded
`counterexampleReviewSample` diagnostic. The first report remains
`reviewRequired` until an audit-, snapshot-, and accepted-journal-bound
semantic review covers the sample with concrete alternatives. Native code
retains the validated review and embeds it in details; later reports and
comparisons reuse only that exact review. The review can retain a judgment, but
it cannot rewrite it. `pathPrediction` and `template` judgment provenance create
high-priority blockers and require a fresh semantic audit rather than an
attestation. This gate separates structural coverage from semantic completion.

## Failure and coverage semantics

Schema version mismatches, stale files, malformed citations, duplicate judgments, and incomplete reports fail without changing the accepted journal. A versioned state does not cross-read or migrate older formats. Recovery from an old or incorrectly scoped snapshot preserves the old directory and initializes a new state at the exact same revision with the corrected scan inputs. Agents replay semantic work only after rerunning evidence selection for the new snapshot. Unsupported or unverifiable forms appear as scan diagnostics and workflow caveats rather than successful empty coverage.
