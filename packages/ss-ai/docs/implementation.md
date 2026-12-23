# Skills utility implementation

## Architecture

The nonpublished workspace packages implement the utility-wide [design](design.md):

- `ss-ai` composes the command-line application and its executable tests.
- `ss-ai-cargo` reads workspace manifests and builds dependency inventories.
- `ss-ai-git` compares immutable Git objects and interprets unified diffs.
- `ss-ai-assessment` validates source inventory and judgment coverage for
  automatic reapproval without provider effects.
- `ss-ai-runtime` supplies process, clock, diagnostics, BOM-aware text decoding,
  and atomic file transactions.
- `ss-ai-review` owns provider-backed review and reapproval operations.
- `ss-ai-review-context` owns local captured evidence, bounded queries, saved
  requests, and input diagnostics.
- `ss-ai-review-workflow` owns local finding artifacts, consolidation, audit
  records, approved projections, shared Markdown rendering, worker assignments,
  bounded shared-document reads, instruction snapshots, focus-area preparation
  and reuse, durable review source checkout, report tooling, HTML rendering,
  and their workflow plans.
- `ss-ai-test-audit` owns immutable local test inventory, searchable evidence
  indexing, bounded classification batches, snapshot freshness, Rustdoc API
  example evidence without doctest test rows, and final
  trace/test/report aggregation plus the self-contained source viewer for
  `ss-test-audit`.

The executable exposes only command paths used by installed skills. Internal
comparison, assessment, and context APIs remain available to sibling Rust
crates without creating standalone CLI surfaces for every library operation.

## Contract generation and validation

The Rust `serde` and `schemars` types that production commands deserialize are
the single source of truth for JSON Schemas. `just generate-schemas` renders the
canonical Draft 2020-12 artifacts under `skills/*/schemas` and copies the
`ss-test-audit` schemas into its Waza workflow fixture directory. Schema
generation preserves version constants, closed-object rules, required nullable
fields, phase-specific shapes, and root selectors from those Rust types rather
than duplicating constraints in a handwritten schema.

CI regenerates every schema in memory and requires a byte-for-byte match with
the checked-in artifact. Negative-parity fixtures exercise rejected versions,
missing required-nullable fields, unknown fields, blank strings, and invalid
phase combinations through both the generated JSON Schema and the production
Rust parser. This combination detects schema drift and parser/schema divergence
without trusting either validator alone.

A universal Markdown contract gate recursively scans `skills/**/*.md` and
generated worker prompts. Every JSON fence declares a `<!-- contract: ... -->`
binding or an explicit non-contract reason. The gate instantiates bounded
placeholders, validates the example with its schema and native Rust parser, and
checks skill-relative Markdown, schema, and prompt paths before execution.

The same gate extracts executable CLI recipes, resolves `{{PLACEHOLDER}}`
values, and parses them through the production `clap` command tree. Semantic
combinations continue through the real handler with isolated fixture inputs so
optional arguments, mandatory shard selectors, and production error boundaries
cannot drift from documentation. Worker-prompt round-trip tests cover the same
generated prompt, workflow guide, manifest, assignment, draft, and publication
boundaries consumed by each live worker phase.

Dependencies flow from command composition toward focused operations and shared
runtime boundaries, never back to the executable. Review selection, provider
evidence, approval authority, and publication stay together because they share
decisions and transaction boundaries. Assessment owns the independent source
and judgment model, while review retains provider-backed authority decisions.
Local context operations do not require provider transport and do not make
review or authorship judgments.
Capture creation composes the review provider adapters with the context
producer. The producer retains the destination lock across collection and
publishes the sidecar before the immutable capture, so readers never observe
a capture without its initial decisions. Semantic decisions use the same
sidecar lock and remain separate from provider evidence.
Clap owns command discovery, unconditional conflicts, and flag-level help. The
composition layer uses role-specific path names and canonical values while
retaining case-insensitive accepted spelling. It does not move
`context prepare` selector validation into parsing, because semantic failures
must still increment the prepared request's diagnostic counters. State
snapshot and restore operations likewise retain validation after invalidation
so an unsuccessful refresh cannot expose prior state.
Command composition validates contract-safe existing-directory inputs before
dispatch and adds the CLI flag name to the shared runtime directory error.
Workflow libraries also validate installed skill directories at their own
boundaries, so direct internal callers receive the same invariant.
The flattened local-workflow clap graph separates contiguous command families
into small sibling groups so generated command builders and help expansion keep
bounded debug stack frames.

**Implementation guardrail:** Add a persisted state file, lock, or schema
field only when an external or final-outcome invariant depends on it.
Provider command parsing runs on a dedicated bounded larger stack because the
flattened clap graph exceeds the default executable main stack on Windows.
Parsed values return to the caller's thread before provider operations begin.
Classification JSON uses the context package's duplicate-preserving parser before
materializing a batch, so conflicting properties cannot disappear before validation.
Local finding operations use the shared runtime transactions to preserve
accepted updates and artifact history.
Phase 1 keeps one immutable copy of each direct or retrieved source in a
private `fa/g-<8-hex>/` generation. `focus_area_index.rs` parses YAML
frontmatter, preamble, heading ancestry, and exact offsets. It resolves local
links relative to the referring document directory and records compact
candidate edges with retrieval and fragment status. A traversal cap records
`truncated`; no later grouping step can turn truncated discovery into a
complete publication.

One `ss-review-prep` worker writes `focus-area-groups.json` into the private
generation. `focus_area_groups.rs` validates stable IDs, complete normative
coverage, exclusions, path scope syntax, and alternative-specific overrides.
`focus_area_render.rs` resolves every complete applicability chain, renders
verbatim source bytes, and emits the focus documents plus `catalog.json`.
`PublishFocusAreas` is the only validation and publication boundary for the
grouping record. It never dispatches a verification worker.

Schema version 5 `focus-area-generation.json` commits a preparation, source
identity, restore lookup key, active generation, and final publication pointer.
The generated `sessionState` identifies the canonical review root, while
`preparationState` identifies its `fa/g-...` generation directory. Consumers
use `preparationState` for direct generation artifacts and continue to pass
`sessionState` to commands that accept `--session-state`. The consolidated
`pwsh-calls/prepare-focus-areas.md` recipe is part of the generation bundle.
Writers hold the session `focus-area-cache-operation` lock and publish complete
`p-<8-hex>` or `c-<8-hex>` directories before changing that pointer. The
publication receipt hashes the immutable index, resolved target bytes,
grouping bytes, rendered documents, and catalog. The cache lookup key remains
separate and contains the source snapshot, mode, grouping schema, and native
inputs. A catalog with `degraded: true` is not restored as a complete cache hit.

Instruction snapshot publication still invalidates active state before source
discovery and commits one immutable `is/<8-hex>/` source identity last. Direct
workers read the generation-local snapshot copy and write their own private
`focus-area-groups.json`. The semantic filter module writes immutable group
inputs and private output directories. Aggregation retains the seal fence while
it selects valid attempts and publishes `sealed-decisions.json` once.
Review-work copies that sealed record and binds reviewer inputs to focus areas,
inventory, groups, and the verified source. Status reads attempts without
changing workflow state.
The generated `reviewerInput` is a typed, versioned record with nonempty assigned
group identities; its selected groups may be empty for wholly excluded shards.
Consolidation validates the candidate snapshot and schema-version-3 merge-only
plan inside the output transaction. Before publication, it validates every
positive merge, full source coverage for each merge, publication destination,
and absence of overlapping source IDs.
Candidate validation performs a coarse thread-ID comparison from the compact
finding index and rejects any individual cluster above the finding cap.
Adjudicator preparation then recomputes connected components from validated
immutable candidates. It uses one grouped assignment only when both component
caps hold; otherwise it creates one bounded unit per cluster with scalar
component identity. Selection retries must authorize the
complete bounded component, so retry preparation cannot silently narrow a
grouped unit. Merge and source-backed synthesis validation compares the full
thread and opening-comment pair, reconciles omitted homogeneous reply targets,
and validates each final consolidated or synthesized target against optional
capture context before publication.
Adjudicator draft ingestion parses each strict `{ "merges": [...] }` document
once, validates assignment and destination authority against its in-memory
items, and requires every candidate cluster assignment to produce an output.
An empty array is explicit; an absent or invalid file fails the aggregation.
The coordinator supplies all unit outputs in one call, and native code rejects
overlapping source IDs with the exact sorted conflicts before committing the
aggregate. It keeps no pending file, buffered draft, component receipt, or
reconciliation digest. Worker input preparation validates the schema-version-6
envelope and
phase-specific paths before publishing the prompt, workflow data, and assignment
as one retained attempt. For `focusAreasStage2`, the source authority is
optional only when no source expectations or repository instructions were
requested and the verified active snapshot is user-instructions-only; a
present source record remains mandatory authority and is verified before
publication. Compact dispatch construction is shared by every phase. The packed
reader validates immutable document metadata, includes
manifest metadata only on the initial page, and accounts for that envelope when
selecting the largest UTF-16-safe slice. Every incomplete packed or
single-document page includes a `nextCommand` built from the resolved executable
and the assignment path. The command selects the next document and UTF-16
offset. Page sizing includes that continuation command and falls back to a
bounded spill without emitting an empty advance. Spill descriptors therefore
carry a concrete `readCommand`, while incomplete spill pages carry their own
advancing `nextCommand`.
Source-dependent preparation retains the verified shared source lock while it
validates each manifest and publishes immutable phase inputs. Native code never
reads shared runtime state. Workers write exclusive attempt files
inside their manifest-owned output directory.

The reusable `private_outputs` module parses attempt files in deterministic
ordinal order, ignores unrelated temporary files, and supports create-new worker
publication plus coordinator-owned write-once aggregation. Sliding-window
preparation checks the latest reserved assignment and skips an open assignment
unless `--include-open-assignments` explicitly requests crash recovery.
`prepare-writeup-assignments` requires a prior attempt and therefore prepares
retries only. A phase status call inspects every attempt, returns bounded
completed, missing, and invalid identifiers, and retains all invalid-attempt
diagnostics even when another attempt completes the item. `allComplete` reflects
complete item coverage; `invalidAttemptCount` counts inspection failures rather
than items withheld. The canonical writeup phase is `writeups`, with `writeup`
as an accepted alias. An aggregate publication reads an existing output as
authority and writes no competing bytes. Status and aggregate results use the
bounded JSON spill path; interrupted aggregation resumes from the same valid
attempts.

Autoreapproval focus-area workers follow the same boundary. The run stores
only immutable batch inputs; each attempt owns one write-once assignment and
private verdict path. The coordinator reads the accepted queue prefix and
short-circuits on the first significant verdict. No attempt-state ledger is
part of the shared run journal.

Phase 5 verifies the source, active pass, and all immutable digests again while
it holds the `audit-decisions.json` transaction. It appends only non-conflicting
policy decisions. If the journal contains a human verdict for a finding, the
late worker request fails and leaves that verdict unchanged. The pass commit is
published after every shard has committed or replayed.
Instruction-source publication writes the active identity-bound root mapping
with an atomic file transaction. The shared session operation lock protects
validation, invalidation, source-tree publication, and mapping adoption.
Learning summaries compose strict readers for the manifest, audit journals,
findings, diagnostics, and identity-bound source mapping. Structured source
spans come from validated applicability metadata. Expanded-reference spans
remain unresolved rather than being attributed to an original configured file.
Finding readers validate reviewer artifacts before building an identifier index,
so persisted IDs remain independent from filenames. Removal pagination maps
validated source records through an optional index and keeps unresolved source
identifiers in a separate field.
Individual audit decision input is normalized before the shared policy and
journal checks. Persisted plans and journals retain strict canonical values,
so normalization does not change the stored schema or approval authority.
Phase 5 preparation retains the shared review-source lock, validates scope and
freshness, then holds the sibling lock for `active-pass.json` while it reserves
a never-reused `pass-NNN` directory and publishes the manifest before the
active record. Commit takes the review-source shared lock, `active-pass.json`
sibling lock, then decision-journal lock. While retaining all locks, it
re-reads and validates the manifest, active source, selected pass, destination
paths, historical and active input digests, and exact shard payload before
appending new shard decisions. This fixed lock order prevents source and pass
retirement from interleaving with commit while keeping journal publication
serialized. A terminated classification attempt follows a different receipt:
the coordinator confirms the runtime outcome, then native ingestion opens the
declared assignment and staging path, verifies the batch's
immutable manifest digest, and commits through the shard audit path. Retired
passes skip only the active-pass selector check; source, journal, input,
shard, and plan verification remain mandatory. No directory scan occurs.
The coordinator persists termination intent before opening the staging file.
Shard commit takes the cumulative ledger lock before the active-pass and
journal locks, records newly published finding IDs in the attempt, and then
publishes decisions. This ordering blocks abandonment during ingestion, and a
retry after journal publication returns the persisted original progress.
Invalid failed-worker output instead records a bounded ingestion diagnostic and
acknowledges the terminal failure without accepting decisions. Classification
preparation previews the complete receipt-backed response and its serialized
budget before publishing reservations.
Complete-plan writing
uses the same validate-before-publish model and opens its transaction only
after the draft and shard coverage checks succeed.
Report commands take the active skill root explicitly, keeping the locked
dependencies and template tied to the skill that invokes them.
Initial overview publication keeps provider effects and the publication journal
in `ss-ai-review`. The command posts bounded Markdown comment bodies directly,
so provider transactions do not depend on report rendering or attachment tools.
Audit and projection operations share the captured-evidence serializer and
exact Git comparison with other review commands. Final review publication
combines these local operations with provider effects and a retained journal
lock in `ss-ai-review`. `ss-ai-review-workflow` owns typed resolved anchors and
publication plans, and downstream provider transactions consume those same
types rather than unvalidated JSON objects. GitHub plans contain no more than
20 comments per review. The injected clock paces review mutations at two
seconds, doubles the active delay to at most 30 seconds after throttling, and
waits 60 seconds between batches or 120 seconds after throttling.

The transport distinguishes explicit GraphQL rate-limit refusals from
ambiguous writes, including secondary-throttle errors that use a null mutation
field. GitHub staging retries rate-limit refusals in place and, for ambiguous
or transient start and finding failures, can perform at most two clean
rebuilds. A rebuild lists pending reviews scoped to the authenticated login,
deletes each pending review, and stages the approved batch again. The batch
record therefore remains self-contained and the schema-v5 journal does not
need draft-discard fields. GitHub performs no `verify_findings` operation
before submission. Submission responses that may have reached the service use
bounded review-state reads; once submission begins, the current run never
deletes the draft or resends an accepted submission.

Ordinary re-entry reconciles a compatible schema-v5 GitHub journal without
manual flags. The publisher classifies batches as submitted, possibly
submitted, or unsubmitted. It verifies submitted batches, polls possibly
submitted batches, and rebuilds only batches confirmed unsubmitted. Proven
self-contributions are removed from the live evidence before the freshness
comparison. The exact prior journal is copied to a collision-checked recovery
sibling only after preflight and recovery validation succeed. Different intent
requires every prior batch to be unsubmitted and every follow-up to remain
pending. Azure DevOps permits fresh start only when no remote write was
attempted; any partial publication fails closed because comments and votes are
immediately visible.
Tracker publication combines the native renderer with provider-specific
preflight and per-item journaled creation and verification. Its typed plan
items preserve the ordered finding, title, and body used by continuation hashes.
Accepted Azure body rewrites become durable before the transaction records a
new creation intent. If saving that intent fails, the same accepted decision
can continue; after the intent is durable, the possible provider write requires
reconciliation instead of automatic replay. Native tracker journals require
the complete adjudication evidence produced by the native utility.
The Cargo inventory has no provider or
network dependency. The focused packages support targeted test builds and
incremental reuse; a cold build of the complete executable still builds its
dependency closure. None of these internal Rust APIs is a supported SDK.

The test-audit package uses the shared runtime to run local commands, read the
clock, publish files, and report errors. `ss-ai` obtains Git identity locally
without initializing provider transport. The package parses Rust and applies
text patterns for other supported languages to discover tests and assertions.
Pinned Git-diff initialization resolves branch refs locally without requiring a
checkout or remote, then uses exact Git blob reads at the resolved head
instead of the checkout and persists complete head text with immutable file
hashes. The exact diff parser exposes edited line numbers, which initialization
uses to retain complete live test owners before candidate review or semantic
batching. Provider shortcuts resolve GitHub or Azure DevOps source and target
commits into this same endpoint model. Later stages consume only that persisted
inventory.
The agent decides what each assertion checks; the utility verifies that
judgments match the audited snapshot and cover every assertion. Report
publication renders scoped files and exact cited evidence into one inert HTML
payload. The renderer hashes the exact bytes it embeds against the inventory
digest; the existing final source validation then rechecks the checkout before
committing the viewer with the JSON and Markdown artifacts. The utility writes
the five artifacts and schema version 1 `manifest.json` directly into one fresh
`reports/generation-N/` directory while holding `reports/publication`, then
commits schema version 1 `reports/latest.json` last. Report generations are
write-once; failed generations remain inert and never replace or delete
earlier committed reports.

The package boundaries follow the subject-owned, one-way dependency practices
used by [cargo-release-plan](https://github.com/folo-rs/folo/blob/db33786ec25196696b46f38e2b60a03bd33ec913/packages/cargo-release-plan/docs/implementation.md)
and [cargo-bench-history](https://github.com/folo-rs/folo/blob/db33786ec25196696b46f38e2b60a03bd33ec913/packages/cargo-bench-history/docs/implementation.md).

The source checkout transaction retains the `review-source.json` sibling lock
across durable state transitions and Git effects. Managed worktrees also retain
one external sibling `w-<16-lowercase-hex>.owner.json` transaction. Whenever
an operation needs both transactions, it acquires `review-source.json` first
and the owner marker second, so preparation, refresh, cleanup, and pruning
cannot invert those locks.
Each owner marker binds its UTC allocation `createdAt` to the injected clock
and must be read from the exact `<worktreeId>.owner.json` filename.
Git repository selection always uses `-C`; commit identities accept only full
SHA-1 or SHA-256 hexadecimal object IDs and source records retain lowercase
identities. Source verification and partial-clone blob inspection first probe
locally with global `git --no-lazy-fetch`. A pinned source verifies both head
and supplied base commits locally before it allows authenticated promisor
fetches. Diff blob prefetch inspects missing object IDs in one batch, fetches
only that set, and verifies the result again without lazy fetching. Checkout
cleanliness checks both ordinary and hidden index state,
then inspect staged gitlinks to require initialized submodule repositories at
their recorded commits and recurse through their cleanliness checks. Before creating or moving a managed worktree, source preparation rejects target commits
containing gitlinks because managed worktrees do not initialize submodules.
Managed worktree creation, checkout, and removal deliberately omit force
switches. A cleanup operation removes an external worktree only after matching
its canonical recorded path, owner marker, Git registration, detached state,
authorized HEAD, and ordinary and hidden index cleanliness, without requiring
initialized gitlink checkouts. Stale registered metadata is removed only for
the one verified external worktree, only when that directory is already absent,
and never when Git marks the registration as locked. Pruning applies the same
authority checks to abandoned owner markers and reports uncertain paths for
manual cleanup instead of forcing or recursively deleting them. Session cleanup
authorizes HEAD only from `review-source.json`; pruning authorizes HEAD only
from the abandoned, validated owner marker.

`prepare-source`, `verify-source`, and `cleanup-source` operate on the schema-v2
record in `{{SESSION_STATE}}/review-source.json`. Managed records bind its
`worktreeId`, `worktreeRoot`, and `ownerSessionState` fields to the external
`sourceRoot`. Review-filter creation and
coordinator queue dispatch verify that record before creating output or claiming
items. Batch and worker-assignment commands forward expected commit and
generation directly into verification, before claiming; their JSON responses
contain one verified `source` projection. Worker-assignment creation rechecks
the record and binds the verified root, generation, and pinned identity through
the immutable prompt document. Filter and
review manifests persist that root and generation, and every manifest-backed
dispatch rejects historical work when either identity differs. Source-dependent
operations acquire the shared source lock before queue or manifest transaction
locks and retain the verified record through dependent publication and queue
commit. Assignment batch builders reuse the already verified record so the
outer operation acquires the source lock once.

The command layer translates named inputs into explicit targets. Provider
adapters turn service evidence into identities, pull requests, and comments.
The selection state machine owns decisions and journal transitions; transport
and storage own external effects. Registration uses the same provider and
identity rules without requiring a selection journal.

## File-backed workflow inputs

`ss-ai-review-workflow` reads deterministic inventory and grouping files into
`InventoryEntry` and `FileGroup`. The inventory operation retains verified source
authority through publication. Phase 2A, Phase 2B, Phase 2C, and Phase 5 then use
the same manifest-input-output shape.

A phase manifest contains exact verified source authority, the upstream sealed
artifact digest, and item descriptors. Preparation writes each item descriptor
to `inputs/<item-id>.json` and creates a private `outputs/<item-id>/` directory.
Assignments carry the installed skill root, absolute executable, source binding,
and selected immutable input. `worker_input.rs` does not allocate queue claims,
capacity reservations, or runtime dispatch records.

Workers publish `attempt-<n>.json` with exclusive creation. The coordinator
selects the first valid attempt for an item and never treats malformed or absent
files as successful negative decisions. Status calls are read-only. Aggregate
commands publish `sealed-decisions.json`, `review-detection.json`,
`writeup-manifest.json`, `findings-index.json`, or `pass-commit.json` once.
After publication, resumes ignore later attempts.

Phase 2B aggregate input contains only `excludedFiles` and `assessments`. Phase
2C aggregate input contains one formatted finding. Reviewer artifacts use one
schema version 4 record and no journal replay receipts. Phase 3 continues to use
its connected-component planning while PR 3 retains the existing explicit
empty-versus-missing worker distinction.

Shared human journals and provider operations continue to use retained locks
and transaction fences. Add a persisted file, lock, or schema field only when
an external or final-outcome invariant depends on it.
## Implementation topics

Read the topics relevant to the responsibility being changed:

- [Test audit](../../../skills/ss-test-audit/docs/implementation.md) explains
  scanning, classification, replay, and report publication.
- [Automatic reapproval](reapproval.md) defines approval recognition, exact source
  evidence, assessment, publication, and supported provider boundaries.
- [Provider evidence and identities](implementation/providers.md) explains
  complete enumeration, coordinate resolution, and non-destructive registration.
- [Transport and authentication](implementation/transport.md) explains process
  and HTTP boundaries, Unicode handling, and request replay rules.
- [Journal transactions and selection](implementation/journals.md) explains
  stage transitions, ownership, locking, and atomic publication.
- [Runtime boundaries](implementation/runtime.md) explains cross-cutting time,
  dependency injection, errors, and command output.
- [Development and installation](implementation/development.md) explains
  validation coverage, platform setup, and executable discovery.

The topic structure separates shared mechanisms from functional areas. For
example, provider evidence supports both registration and selection, and the
time boundary supports both claim decisions and transport recovery waits.

## Assessment checkpoints

`ss-ai-assessment` owns the immutable unit manifest and exact conclusion coverage.
`units.rs` groups complete source hunks and provider discussion records,
including noncontiguous replies, then splits oversized text at exact scalar
ranges. The manifest covers the original serialized documents rather than a
second reconstruction of their bodies. Source/thread bindings accompany split
records through bounded digest-based binding references. Exact metadata remains
in the covered original ranges rather than being repeated on every fragment.
Workers use the stable parent to reacquire related evidence. Unit bounds reserve regular worker
context for policy, exact follow-up evidence, and reasoning.
Compact unit listings retain the references and sizes needed to schedule reads
without repeating range metadata. Units have independent receipts, so workers
can request their pages in parallel while the journal serializes updates. Complete
document coverage still requires each unit and its bindings.

The unit read plan groups independently addressable windows using serialized
evidence responses, including escaping and bindings. Fixed-size token fields
allow windows to finish in any order without requiring a manifest request before
every window. Planning simulates delivery on a private copy and never records
receipts. It reuses that copy across units rather than copying the full source
capture for each planned page.

`conclusions.rs` accepts grouped semantic conclusions and final synthesis.
Short references select inventory positions only within the exact snapshot and
state token. Native code expands groups into exact change judgments, binds policy,
patches and requested context, and derives conditional replacement digests.
This keeps evidence bookkeeping outside agent-authored prose without weakening
per-change validation. `read-next` stages required-document delivery using actual
serialized response sizes and current contiguous receipts; only the fitting batch
commits. Optional change selection filters patches and their requested context
before batching, so targeted assessment does not require worker-managed offsets.
A changed local token fails without receipts and requires no new snapshot.

`checkpoint.rs` owns immutable transport units and dependency digests.
Discussion notes and explicit checks are optional low-level records, not worker
workflow obligations. Final synthesis carries material discussion and remaining
concerns directly; native code binds all final judgments and discussion and
completes atomically on direct paths. When applicable user-scoped focus areas
exist, it persists the core synthesis and advances a digest-bound queue of
bounded batches. `advance-focus-areas` can reserve up to sixteen live attempts.
Each assignment has a monotonic write-once revision under
`fa-batches/<snapshot>/`, and the journal owns authority for the current
attempt. The assignment carries the run path and PR ID. `read-focus-area-batch`,
`record-focus-area-batch` binds the snapshot, assignment digest, batch ID,
attempt ID, and private verdict path; stale ownership is rejected. Queue-order
acceptance completes immediately on a `significant` strong-violation verdict
and stops consuming later worker files; otherwise the coordinator folds all
batch verdicts when the final item finishes
(see [automatic reapproval](reapproval.md#evidence-and-publication)).
Unresolved concerns prevent renewal even with a favorable label. Atomic batch requests
stage all reads or judgments against a state token before committing, reducing
round trips without allowing partial results. Earlier run schemas require a
fresh run and assessment; existing files are left untouched.
Source-context batches register known ranges in one transaction, without
recording semantic progress. Batch read responses put their common
snapshot and read token in the shared envelope rather than repeating them for
each evidence page. They omit repeated progress and unit IDs already carried by
page references; progress remains available from assessment metadata.
The semantic state token binds judgments and required evidence identities.
Evidence views do not change the semantic transaction.

The shared dependency reader validates citations and bindings at recording and
reload boundaries. Replacements invalidate transitive dependent records. The
cumulative judgment binds final judgments, discussion, and any recorded obligations.
The review run persists time, work, and
worker reservations before work so recovery cannot renew those budgets.

Automatic reapproval protocol `DirectV3` persists assessment state under
`ss-ai-assessment/state/v5`; evidence preparation is complete and content bound.
During preparation, `discussion.rs` projects provider responses into closed
GitHub and Azure DevOps structs, then writes one immutable
`self-requests/<snapshot>.json` document before committing the assessment
authority. The document contains exact-account requests, per-commit timestamps,
the relevant commits for every canonical change in `changeCommits`, eligible
commit IDs for each request, and fail-closed chronology diagnostics.
`ss-ai-git` supplies post-anchor commit paths and parent links from complete
endpoint ancestry. GitHub uses corroborating pull-request timeline commit or
force-push records. Native preparation also materializes the best available
history for each force-push before and after tip. A force-push timestamp applies
only when local Git proves the commit is reachable from the after tip and not
the before tip; unavailable ancestry leaves the commit chronology
unproven. Azure DevOps uses the earliest provider iteration whose source commit
contains the fixing commit by Git ancestry.

Native preparation materializes the complete self-request document before a
refusal can complete. Focus attempts receive the bound extraction through the
immutable assignment and request reader. `Significant` and `Uncertain` focus
verdicts, exemption-bearing `Insignificant` verdicts, and core refusals fail
closed when that evidence bundle is incomplete. Every accepted
exception validates the provider ID, authenticated account, canonical change,
and eligible chronology against the immutable extraction. The request digest,
policy digest, and all persisted exemptions participate in the final decision
digest. Shared focus-area artifacts never contain PR-specific overrides.
The review budget persists native completion time, paused stale-recovery time,
excluded idle time, and journal-serialized `PhaseTimings`. `prepare` validates focus-area readiness before
starting the examination clock, then persists that clock before source
preparation. The active-work limit is the base core allowance plus ninety
seconds per deterministic focus-area batch, capped before the publication
reserve. Discovery, inspection, and focus-area generation therefore never
consume the PR budget. All semantic completion commands share the final
work-time check and freeze the clock only after that check succeeds. Authorized
stale refresh pauses and later resumes the remaining active budget without
charging regeneration time. Finalization takes a separate deadline
from its invocation time and checks it at the existing pre-effect boundary,
so delayed parent observation cannot corrupt assessor timing or bypass
freshness checks.
