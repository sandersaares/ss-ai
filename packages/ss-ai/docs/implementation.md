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
Provider command parsing runs on a dedicated bounded larger stack because the
flattened clap graph exceeds the default executable main stack on Windows.
Parsed values return to the caller's thread before provider operations begin.
Classification JSON uses the context package's duplicate-preserving parser before
materializing a batch, so conflicting properties cannot disappear before validation.
Local finding operations use the shared runtime transactions to preserve
accepted updates and artifact history.
Focus-area generation keeps reference expansion, authored maps, rendered
artifacts, and scope verification inside one private `fa/g-<8-hex>/`
generation directory. Deterministic skeleton generation writes
`skeletons/sk-<digest>.json` before committing its path and SHA-256 to the
active generation authority. Categorization assignments use a write-once
manifest and carry bounded file references rather than inline chapter lists.
Assembly renders once into `a-<8-hex>/` and commits
`assembly-current.json` last. Publication copies verified output into
`fa/p-<8-hex>/`; cache restore writes into `fa/c-<8-hex>/`. Readers select
only the revision committed in schema version 4 `focus-area-generation.json`,
so interrupted revisions remain inert. No focus-area publication renames or
deletes directory trees inside session state.
Every focus-area lock acquisition follows one top-down order: the session
`focus-area-cache-operation` lock, the session `focus-areas` lock, the
generation `focus-area-cache-operation` lock, the generation `focus-areas`
lock, the generation `focus-area-map.json` lock, and finally the generation
`scope-verification.json` lock. Writers never acquire a parent-session lock
after a generation-local lock. Each operation retains only the locks needed
for its complete transaction and uses shared mode for validation reads.
The runtime `rename_directory` helper is restricted to external roots, such as
the cache, report-tool installation, and managed worktree roots. Session-state
publication uses direct write-once directory creation and file transactions.
Its Windows directory-only access-denied retry does not extend the narrower
single-file `FileTransaction` retry policy.
The owner can reopen only the active unpublished generation. Reopening uses the
generation and session lock order and removes the prior verification record so
old findings cannot survive repaired expansion. Reference outputs retain
independent whole-file and fragment-qualified section claims. A map inspection
holds a shared generation lock and paginates stable chapter order; rendered
comparison also takes the shared artifact lock in publication order.
Verification records append digest-bound chapter observations transactionally.
The latest observation is effective, and opposite verdicts require explicit
adjudication. Target chapter digests bind incremental shards while rendered
comparison remains category-wide. Record resolves assignment authority after
loading the coherent map and before opening the verification transaction, so
assignment bytes use the existing shared lock hierarchy and cannot weaken the
verification file's append transaction.
The publication verifier trusts the committed assembly digest and checks the
schema version, active generation, clean verdict, and map digest without
rehashing or re-rendering immutable assembly outputs. Publication rehashes the
source and copied output trees to detect changes during staging and validation.
The orchestrator-owned snapshot command writes copied sources into one fresh
`is/<8-hex>/` revision, writes schema version 2
`instruction-source-snapshot.json` at the session root, and then commits schema
version 4 `focus-area-source-identity.json` with the source-root mappings. A
successful snapshot binds identity even for an empty source tree. Restore
rejects an empty input unless the `ss-autoreapprove` caller recognizes
`externalFileCount == 0` and skips restore and generation; `ss-review` always
retains built-in guidance. Schema version 4 `focus-area-generation.json` stores
`restoreStatus` and the `RestoreOutcome` transition from `pending` to either
`hit` or `confirmedMiss`; invalidating a restored hit also produces
`confirmedMiss`. It also binds the source revision, publication revision, and
relative publication directory. Before publication or restoration supersedes
an active generation, the generation operation lock commits
`generation-seal.json`; generation-local mutators reject sealed work without
acquiring a parent session lock. Diagnostics reach durable storage before
`confirmedMiss`, so `worker-assignment --phase focusAreas` and
`begin-focus-area-generation --preparation-identity` can atomically reject a
pending restore, hit, stale identity, or non-continuation active generation.
`begin-focus-area-generation` accepts a sealed generation only when the active
record has no committed publication; it leaves the sealed generation and any
partial publication directory in place and commits a new private generation.
Initial focus-area assignment preparation and retained-state continuation in
`worker_input.rs` validate their bindings under the same exclusive
`OperationLock` used by snapshot, restore, validation, and generation start.
This mutual exclusion prevents those paths from observing or publishing
different transition records for one preparation identity.
The semantic filter module publishes an immutable snapshot directory and a
group queue with generated `decision-NNNN.json` targets. Every decision
mutation acquires `seal.lock` before its per-decision lock; sealing retains the
same outer lock while validating every snapshot and consolidating one
write-once `sealed-decisions.json`. Review-work copies that sealed record into
its own directory and uses the validated handoff to bind reviewer inputs to
its focus areas, inventory, groups, and reviewer journals. This
separates worker relevance judgments from deterministic coverage validation.
Read-only status follows the same synchronization order: filter inspection
retains the shared seal fence, while detection and writeup inspection opens the
artifact before its journal and releases each reviewer pair before continuing.
Status classification uses strict validation for completion and leaves pending
receipts as replayable in-flight work.
Consolidation validates the candidate snapshot and merge outcome plan inside
the output transaction, then checks cluster-level adjudication completeness
before publication. This keeps incomplete or inconsistent Phase 3 decisions
from partially replacing a consolidated artifact.
Candidate validation performs a coarse thread-ID comparison from the compact
finding index and rejects any individual cluster above the finding cap.
Adjudicator preparation then recomputes connected components from validated
immutable candidates. It uses one grouped assignment only when both component
caps hold; otherwise it creates one unit per cluster with scalar component
identity and reconciliation metadata. Selection retries must authorize the
complete bounded component, so retry preparation cannot silently narrow a
grouped unit. Merge and source-backed synthesis validation compares the full
thread and opening-comment pair, reconciles omitted homogeneous reply targets,
and validates each final consolidated or synthesized target against optional
capture context before publication.
Adjudicator draft ingestion parses each strict outcome document once, validates
assignment and destination authority against its in-memory items, and commits
those exact typed items in one plan transaction. Buffered component records
merge with prior pending state. Explicit coordinator reconciliation expands the
component's pending assignment authority, requires full component coverage, and
removes only the resolved records after plan publication. The same manifest
retains canonical assignment paths, complete component clusters, and a SHA-256
digest of the canonical outcomes. Receipt-backed retries validate that authority
and confirm exact plan membership before returning without a new append.
Worker input preparation validates the schema-version-4 envelope and
phase-specific paths before publishing the prompt, workflow data, and assignment
as one retained attempt. For `focusAreasStage2`, the source authority is
optional only when no source expectations or repository instructions were
requested and the verified active snapshot is user-instructions-only; a
present source record remains mandatory authority and is verified before
publication. Compact dispatch construction is shared by every phase. The packed
reader validates immutable document metadata, includes
manifest metadata only on the initial page, and accounts for that envelope when
selecting the largest UTF-16-safe slice.
Source-dependent preparation retains the `VerifiedReviewSource` shared lock,
then validates the manifest or seal before acquiring any queue, claims, or
classification-pass transaction; the dispatch-ledger transaction follows those
transactions. Retaining the source guard through publication keeps the
verified authority immutable, while this ordering prevents a worker from
holding dispatch state while waiting for source verification.

The reusable dispatch-ledger module persists a closed schema version 2 keyed by
`DispatchPool`. Filter preparation uses `<state>/filter-groups`, reviewer
preparation uses the review-work authority directory, and writeup preparation
uses `<state>/writeups`; each initializes an empty authority-bound ledger
before its first durable claim. Preparation retains the source guard, then the
coordinator queue or claims transaction, then the ledger transaction. It
publishes queue claims before the ledger and recovers missing ledger rows from
those durable claims on the next open. Replacement preparation retains the
queue or claims transaction through queue supersession, retirement of the old
attempt, and the replacement ledger commit. A missing ledger over existing
claims is rejected rather than migrated. Recovered batches reuse the next
monotonic batch identity and a deterministic canonical receipt.

Phase 5 uses one cumulative ledger at the classification-shards root rather
than a ledger inside each pass directory. Each batch and attempt stores its
immutable pass, and every batch stores the exact pass-manifest digest. Changing
the active pass rebinds only the ledger's current authority; it never removes
earlier attempts. The barrier and reservation count therefore include every
pass. Classification claims are ledger-authoritative, so an assignment
published before its ledger transaction is an unreferenced harmless orphan,
while a ledger write cannot disappear behind later pass activation. Phase 5
attempt names combine pass, shard, and pass-local ordinal identities.

Ledger transitions validate the batch receipt and immutable attempt-to-agent
mapping in one atomic transaction. Runtime names are correlated when supplied;
otherwise the ledger records that correlation as unverified. Binding requests
reject duplicate attempts or agents before mutation. Runtime-name reconciliation
can bind only claimed attempts, so terminal and uncertain states cannot be
resurrected. Failure records carry attempt-local evidence, and reconciliation
compares that identity before applying a failure. Routine ledger reads and
writes check schema compatibility and each operation's pool, authority, claim,
pass, capacity, and transition invariants. Full-ledger integrity scanning is
reserved for explicit `validate-dispatch-ledger` recovery diagnostics.

Reconciliation snapshots authority and queue evidence, releases filesystem
locks before inspecting runtime or journal state, and reacquires the ledger
transaction before any explicit apply. Read-only inspection returns an in-memory
empty projection when both the ledger and claims are absent. O(1)-bounded
diagnostic pages use exclusive-after cursors derived from the last processed
attempt, while the façade drains every page and returns aggregate counts.
`peakOccupiedSlots` tracks the largest durable reservation count.

The `advance-review` façade calls these same primitives for filter groups,
reviewers, writeups, and classification shards. Its pure
planner produces `RunTasks`, `WaitForTasks`, `NeedReconciliation`,
`NeedAgentJudgment`, or `PhaseComplete`. An abandoned or otherwise incomplete
claimed reviewer with no live reservation and no queued work produces
`NeedAgentJudgment`; diagnostics use capped samples and durable journal paths.
Only explicit durable transitions are written, and `advance-journal.json`
retains the action digest and decision reason so interrupted coordinator ticks
can replay deterministically.
File status probes open the target before inspecting metadata, distinguish a
missing path from access and file-type failures, and parse staging JSON as an
observational result. Assignment and startup commands do not create or lock
those observed files.
Writeup preparation reuses the whole-manifest detection barrier and canonical
artifact-before-journal validation. Adjudicator preparation parses cluster
proposals, builds an exact finding-to-artifact table, and emits no separate
component artifact. The cluster reader accepts multiple indices, deduplicates
the union deterministically, and includes per-cluster membership in its version
2 response. Both batch commands
allocate deterministic attempt directories and enforce the serialized batch
budget without introducing coordinator queue claims.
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
types rather than unvalidated JSON objects. GitHub submission responses that may have reached the
service are reconciled with a completed-review readback before publication can
continue; reconciliation never resends the submission.
An explicit retry accepts only a failed GitHub journal whose draft deletion
succeeded and whose operations cannot have escaped the draft. It copies the
original journal to a collision-checked sibling before a new transaction can
replace it; attempted replies, uncertain discard, and uncertain completion
remain blocked.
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
identities. Checkout cleanliness checks both ordinary and hidden index state,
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

`ss-ai-review-workflow` exposes typed inventory and group readers from
`file_inventory.rs`. The inventory builder retains the shared verified-source
lock through Git or filesystem enumeration and atomic publication. Change
inventories use `ss-ai-git` name-status records with batched endpoint object
sizes; existing-state inventories recursively enumerate regular files and skip
`.git` and symlinks. Grouping uses stable path ordering, bounded directory
buckets, and greedy adjacent merges. Review-work and semantic-filter readers
deserialize these deterministic files directly into `InventoryEntry` and
`FileGroup`; they do not inspect JSON values field by field.

`focus_area_leaf.rs` keeps assignment schema version 2 and batch-manifest
schema version 3. Batch manifests omit `model`; `FocusAreaLeafHandbackRequest`
schema version 1 carries an O(1) authority envelope for required nested
dispatch. Batch validation accepts either a manifest directly or a hand-back
path, binds the exact manifest digest, and rejects stale generation identity.
`learning.rs` validates proposal bytes under the operation lock before resolving
approved selections and adjustments into a schema-version-1
`ApprovedLearningPlan`.

`completion.rs` verifies Phase 1 inventory, Phase 2 filter and review-work
barriers, consolidated findings, policy classification, source cleanup, and the
selected terminal destination. It aggregates failures into one invalid-state
diagnostic. Paused and escalated checks remain structured observational reports.

`ss-ai-git` detects promisor remotes and prefetches raw-diff blob object IDs
through an authenticated batched `cat-file` request. It then repeats the object
check with promisor fetching disabled, so `prepare-source` cannot hand a
partial clone to isolated workers while required blobs remain missing.

`ss-ai-test-audit` materializes schema-version-1 `audit-assignment` envelopes
from a validated active audit, exported batch, contract profile, skill root, and
selected worker authority. `proactor.rs` materializes repository schedules,
handoffs, prompts, responses, and schema-version-2 retained decision state. The
state records every consumed prompt identifier so an older prompt cannot reopen
after a later decision. These native outputs are parsed directly by consumers;
`workflow_input.rs` remains limited to unavoidable LLM-authored merge outcomes,
authorship batches, and revalidation selections.

Workflow producers write immutable, typed files with an explicit
`schemaVersion`. Native readers deserialize these records into the same Rust
types where the workflow uses a typed boundary. Other readers deserialize
`serde_json::Value` and check the exact current `schemaVersion` before applying
record-specific checks. Semantic validation remains at external and LLM-authored
input boundaries, while readers preserve freshness and active-state checks and
destructive paths preserve ownership checks. Publishers use atomic file
transactions. Read-modify-write operations retain the applicable sibling locks
for the complete transaction. Incompatible records fail without migration or
state changes.

Coordinators pass artifact paths instead of variable-sized payloads to
subagents. `worker_input` builds `worker-assignment` schema version 4 for the
Phase 1 preparation roles, `filter`, `review`, `autoApprove`, and `writeup`.
Phase-specific required and forbidden fields keep an assignment limited to its
authority. `worker_input` validates `autoApprove` assignments against the
active pass, review-work manifest, scope, and selected shard before resolving
the shard placeholders. Readers use direct schema-versioned
`worker-assignment` records. `FocusAreasContinuation` readers retain
active-generation and drained-batch checks without repeating validation of the
immutable assignment shape. Rolling-pool preparation shares assignment
creation with single-item recovery. `prepare-next-writeups` pages the pending
manifest queue, allocates deterministic attempts, and returns only bounded
descriptors and compact dispatch prompts.
The canonical compact builder selects OS-native PowerShell or POSIX quoting and
emits only one bootstrap command. Writeup claim replay validates against the
same builder. `worker-document --all` writes `firstActivityAtUtc` atomically and
write-once to the attempt's diagnostics record. Review status combines durable
claim/completion windows with that value to compute read-only concurrency and
latency telemetry without changing queue schemas.

Instruction snapshot publication invalidates active preparation and source
identity before discovery, then writes one immutable `is/<8-hex>/` revision.
It atomically writes the version 2 `instruction-source-snapshot.json` and
commits the version 4 `focus-area-source-identity.json` last. Failed or
uncommitted revisions remain inert on disk.
Focus-area generation keeps an exact copy in its private generation and
reads `ss-ai`-written snapshot and identity records directly under the
operation lock. Readers check schema compatibility, active identity, and
source-tree freshness without recounting live-tree files or rehashing
`instruction-source-snapshot.json`. The
`FocusAreasContinuation` version 2 reader accepts only tagged typed outcomes and
has no version 1 recovery path. Reference expansion, chapter categorization,
category-verification shards, and whole-map finalization use dedicated strict
leaf-assignment files. Batch preparation validates assignment digests and
cross-item invariants, then compares existing active journals while the
generation lock is retained. Ready pages re-establish shared authority once and
verify only the immutable assignment bytes they return. Batch preparation publishes the sibling ownership journal before its manifest
activation marker. Under the retained generation lock, preparation reuses exact
immutable batches and rejects work still owned by another live batch. Dispatch
intent rechecks the assignment and verification binding, then enforces
generation-wide exclusive ownership and the 16-slot live-capacity boundary
before mutating the journal. Every transition after `intent` matches the
attempt token, while the journal retains each attempt's complete timestamp
window for latency, vacancy, and empty-pool telemetry.
Reconciliation follows bounded verification-status pages, reuses the checked
snapshot across shard items, and validates durable stage artifacts before
writing continuation after the drain barrier. A completed reconciliation
atomically writes schema version 4 outcome counts, outcome kind, map digest, and
timestamp into the sibling dispatch journal. Schema version 4 verification
attempts retain a distinct round record for each `(roundId, mapSha256,
selectionMode, selectionSha256)` identity and retain all earlier attempts.
The active round must match the current top-level tuple, and every attempt must
reference a retained round. Focus-area batch manifests and dispatch journals
use direct schema-versioned reads. Transition checks retain round freshness,
drain barriers, exclusive ownership, and live-capacity enforcement. When a map
changes, preparation inspects active
finalizers and prior-round shard journals before publishing a new attempts
record; prior-digest shards must be completed and durably reconciled, while
same-digest shards use ordinary reconciliation. Map repair validates removal
identities and replacement conflicts before mutation, removes requested
chapters before replacement merging, then prunes unused categories in the same
file transaction.
`list-used-focus-areas` pages unique reviewer-used paths in manifest order,
validates every serialized page against the output budget including empty
pages, and binds each continuation page to the first page's `manifestSha256`.

Phase 9 uses the same boundary in both directions. Proposal validation derives
document and per-proposal digests from `learning-proposals.json`. The
document records `reviewedRepositoryPath` for reviewed-repository authority and
`skillRepositoryPath` for skill-owned edits; skill targets must belong to the
declared repository. The `approved-learning-plan` validator binds every approved
edit to those exact digests, source-root authority, target repository, and
target file. A worker that applies learning receives the plan path and cannot
derive authority from conversation-local edits.

Each deterministic consumer validates the LLM-authored input it actually
accepts. Typed records use `deny_unknown_fields`, derive trusted identities and
digests from immutable inputs, and verify references, uniqueness, and role
boundaries before mutation. Command docs remain the user-facing argument
surface; skills do not reproduce these checks with ad hoc JSON projection.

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
`record-focus-area-batch`, and `reconcile-focus-area-batch` bind the snapshot,
assignment digest, batch ID, and attempt ID; stale ownership is rejected.
Queue-order acceptance completes immediately on a `significant` strong-violation
verdict and short-circuits later live or pending work; otherwise the native
state machine folds all batch verdicts when the final item finishes
(see [automatic reapproval](reapproval.md#evidence-and-publication)).
Unresolved concerns prevent renewal even with a favorable label. Atomic batch requests
stage all reads or judgments against a state token before committing, reducing
round trips without allowing partial results. Earlier run schemas require a
fresh run and assessment; existing files are left untouched.
Source-context batches register known ranges in one transaction, without
recording unread text as delivered. Batch read responses put their common
snapshot and read token in the shared envelope rather than repeating them for
each evidence page. They omit repeated progress and unit IDs already carried by
page references; progress remains available from assessment metadata.
The semantic state token excludes read receipts so independent deliveries do
not invalidate a pending judgment batch. Judgment submission checks the current
receipts under the same transaction that records the judgments.

The shared dependency reader validates citations and bindings at recording and
reload boundaries. Replacements invalidate transitive dependent records. The
cumulative judgment binds final judgments, discussion, and any recorded obligations;
read receipts establish delivery only. The review run persists time, work, and
worker reservations before work so recovery cannot renew those budgets.

Automatic reapproval protocol `DirectV2` persists assessment state under
`ss-ai-assessment/state/v4` and read bindings under `ss-ai-assessment/read/v2`.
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

`read-self-authored-requests` is a journal mutation, not a read-only query.
Core delivery advances the assessment's exact `self-requests` receipt. A focus
attempt journals a union of character ranges bound to the snapshot digest,
assignment digest, batch ID, and attempt ID, while the assignment binds the
request digest. `Significant` and `Uncertain` focus verdicts, exemption-bearing
`Insignificant` verdicts, and core refusals fail when the required complete
receipt is absent. Every accepted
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
