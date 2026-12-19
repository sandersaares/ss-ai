# ss-review implementation

## Purpose and abstraction level

This guide explains how the implementation upholds the tenets in `design.md`.
It describes architectural boundaries, information flow, state ownership, and
failure semantics. Phase order, agent prompts, command examples, and operational
recovery instructions belong in `SKILL.md` and the `pwsh-calls` documents.
Field-level schemas and service payload details belong beside the code and its
tests.

The implementation follows a functional-core, imperative-boundary shape:

```text
Analysis:
  review orchestrator -> bounded workers -> invariant-enforcing commands
                                                |
                                                v
                                  deterministic finding models
                                                |
                                                v
                                     versioned artifacts

Evidence:
  remote service -> transport -> adapter -> canonical model -> artifacts
                                                               |
                                                               v
                                             bounded local query -> agent

Publication:
  artifacts -> renderer and planner -> adapter -> transport -> remote service
```

The inner layers reason about review concepts. The outer layers translate,
persist, and communicate. A service-specific concept must not cross inward
unless the review model genuinely needs it.

## Orchestration boundary

The agent executing the review owns workflow state and user interaction.
It decides which bounded work can run concurrently, validates the artifacts
returned by that work, and suspends at user decisions.

The invocation always uses the complete multi-phase pipeline; diff size and
repository-instruction authorization do not admit a direct review. Competing
review skills remain inactive. The orchestrator treats documented human gates,
the pre-Phase-8 closed-target path, explicit cancellation, and exhausted
recovery as the only non-complete exits.

Proactor handoffs supply a per-cycle review-state directory for artifacts and
worker outputs, isolating fixed filenames from other reviews in the same
session. They also supply the active selection journal. The review orchestrator
retains the native `proactor-handoff` path and derives the continuation
context, latest loop instruction, pull request URL, journal, review-state
directory, checkout, and initial capture from that file. On interruption
or compaction before final publication, it verifies that binding with the
active-reservation check and requires the result to match the handoff before
consuming any retained artifact. If `review check` returns `targetClosed`
before phase 8 (without prior closed-PR publication authorization), a proactor
handoff returns `targetClosed` to proactor stage 5 so it can run
`review abandon` and continue to the next eligible pull request. After phase 8 completes, it does not rerun the
pre-publication active-reservation check. Phase 9 instead verifies the selection
journal, review-state paths, and durable phase-8 completion record against the
same established identity. That record can be the publication result or a maintained
checkpoint entry for a `nothingToPublish` or successful tracker outcome; either
binds the exact final reviewed source commit and review identity. A failed or
ambiguous phase-8 outcome remains in publication recovery. Standalone reviews have no proactor journal, handoff identity, or source-commit requirement
and resume from their own review checkpoint and
artifacts. These stage-aware checks prevent a completed prior cycle's
`findings.json`, rendered audit, or other fixed-name artifact from being
mistaken for current work.

It verifies that journal immediately before the first publication write. A
phase-8 path with no remote write records its identity, final source commit,
destination, outcome, and reason in the maintained review checkpoint before
learning starts. A successful tracker publication records a corresponding
checkpoint that binds its result to the cycle identity and final checked
source commit. Standalone no-write checkpoints omit unavailable identity and
commit fields. A proactor review returns to the proactor only after phase 9
completes; that workflow marks completion and owns further selection. The
proactor's `review complete` operation validates the active claim and
ownership after learning without requiring selection eligibility. A standalone
review finishes phase 9 without a handoff. A skipped or otherwise
unrecognized user-input result leaves dependent state unchanged and suspends
the review.

Reasoning-effort and context-tier choices in `SKILL.md` are passed as explicit
spawn arguments. The custom agent profile owns the model for Phase 1–5, so
those dispatches omit `model`; Phase 9 remains explicit. Every subagent uses medium reasoning effort,
including child-nested workers and retries; delegated prompts carry that
requirement to any child-local nested dispatch. The orchestrator's preflight
requires only structural support for the installed worker profiles and spawn
fields. It does not interpret schema prose for cross-field compatibility.
Runtime rejection of a required value fails closed. That includes independent
Phase 2C writeup dispatch and any Phase 1 `ss-review-prep` leaf returned by an
owner. It does not prove that the owner can dispatch a leaf itself. Review
workers and retries receive their configured context
tier explicitly. Synthesis and Phase 5 auto-approval workers receive the
long-context tier. Phase 9 learning runs as a background runtime task (Gemini 4
Neon, medium reasoning effort) awaited by the orchestrator; the worker performs
evidence analysis and, after the orchestrator obtains user approval, prepares
any approved pull requests in new Git worktrees. Unspecified context tiers
remain runtime preferences.

The native worker-assignment version 4 builder places the internal task-only
boundary in both the immediate dispatch prompt and the materialized phase
prompt. Review, filter, and writeup dispatch prompts use the same compact
bootstrap because their static worker policy lives in the installed custom
agent profile. They include the reader command and assignment path, not shared
documents, workload lists, command templates, or recovery documents. The
builder disallows app project/chat session primitives as internal worker
substitutes.
The `ss-review-prep-nested` Phase 1 focus-area owner may emit
`NESTED_TASK_DISPATCH_REQUIRED` only when nested dispatch is unavailable or a
required spawn setting is rejected. `prepare-focus-area-leaf-handback`
materializes a compact v1 artifact bound to the validated batch manifest,
generation, stage, continuation gate, and blocker. It has no model or per-item
arrays. The orchestrator validates it with `--handback-path` and forwards each
compact generated bootstrap, records journal ownership, waits for a validated
drained batch, and then resumes the
owner only if its handle is live and resumable. A non-resumable or terminated
owner receives a bounded fresh `ss-review-prep-nested` replacement carrying
the retained state and validated result. The assignment builder accepts this
state only through strict continuation JSON supplied with
`--continuation-path` and records the canonical path in `assignment.json`.
It reads the active
generation state and rejects missing, stale, or cross-session generation,
preparation-identity, and canonical preparation-directory bindings.
Assignment publication revalidates those bindings while retaining the session
operation lock, so a source snapshot or cache restore cannot replace the
generation before the immutable assignment becomes durable.

`prepare-focus-area-leaf` materializes strict reference-expansion and
chapter-categorization assignments, and `validate-focus-area-leaf` validates
their corresponding durable results. `prepare-verification-shards` pages
file-backed verification assignments, preserving the empty-map and
single-category fast paths while bounding ordinary shard dispatch.
`prepare-verification-finalizer` creates the whole-map assignment. Workers
receive only the selected assignment path; source chapters, category IDs,
shard metadata, and repair selections remain in validated files.

`generate-focus-area-skeleton` parses true YAML frontmatter, extracts
structural preamble, preserves substantive headingless guidance as chapters,
splits at heading and reference-output boundaries, and derives direct-source
provenance before categorization. It publishes a content-addressed skeleton and
commits its path and digest last in the active generation record.
`prepare-categorization-shards` keeps chapters from one source file together and
persists a write-once assignment manifest; worker and runtime dispatch prompts
carry only the immutable assignment path.

`prepare-focus-area-leaf-batch` validates all assignments and batch-wide
invariants into an immutable manifest, reusing an existing manifest for the
same immutable assignment set and rejecting overlapping active work.
Its schema v3 batch manifest does not carry a model; the installed
`ss-review-prep` profile supplies Phase 1 leaf model selection.
`record-focus-area-leaf-dispatch` mutates the sibling journal under a retained
file transaction. Intent returns an attempt token, and each later transition
must present it; active ownership also retains its exact agent identity. The
rolling pool counts dispatching, active, and uncertain items; each item permits
at most three total attempts. `reconcile-focus-area-leaf-batch` validates stage
output, separates retryable missing observations from verified repair evidence,
and writes `FocusAreasContinuation` v2 only after the drain barrier.

An `ss-review-prep` leaf never dispatches grandchildren or emits this
hand-back. A leaf hand-back or unvalidated result is invalid. The orchestrator
excludes a live writer, validates durable state, and follows the stage restart
rules before a bounded clean leaf redispatch. The initial launch counts toward
three total attempts; uncertain ownership or budget exhaustion stops
reconciliation. Phase 2 review workers persist assessments and finish
detection. A failure to perform the native Phase 1 call never authorizes a
persistent app session or degraded spawn configuration.

Stage 3 scope verification inspects category-sharded chapter sets through
bounded `summary`, `chapters --category-id`, and `compare --category-id` modes.
Each leaf records only its assigned current-digest observations and optional
appended omissions in `PREPARATION_STATE/scope-verification.json`. A
lightweight map-wide finalizer records the final semantic verdict through the
verification command, which maintains
`PREPARATION_STATE/scope-verification.json`. The continuation gate validates
the generation, canonical map path, assembled map SHA-256, exact rendered-output
SHA-256, and current digest for every chapter before accepting `clean` with no
omissions and a non-empty summary. Record operations merge chapter entries and
append-only omissions under the strict
`OPERATION_LOCK -> focus-areas -> map -> verification` order. Recording a
clean verdict holds the
generation operation lock before the rendered-output artifact lock, computes
the digest, and rejects outputs missing or differing from the map renderer.
Publication recomputes and validates that digest while staging the same locked
artifacts. This gate also applies to verified empty maps, which require
explicit empty-map confirmation. A `needsRepair` verdict rebuilds the map or reopened expansion. The owner
drains all shards, maps remaining chapters to affected categories, and reruns
verification only for those categories. A finalizer can replace an old output
digest after a pure reorder, because it supplies fresh whole-map compare
digests. A missing or unparseable verdict blocks publication.

The v2 verification assignment binds `targetChapters` to expected chapter
digests, so unchanged digest histories do not cause semantic re-judging.
`scope-verification.json` retains append-only observations by chapter and
digest. The latest observation is effective, and an opposite verdict requires
an adjudication naming the superseded verdict. Defect submissions contain
structured semantic records rather than freeform notes.

Late expansion repair uses a generation-fenced reopen operation on the active
unpublished generation. It changes finalized expansion to an unknown state and
removes prior verification. Fragment-qualified section references retain
independent output ranges alongside whole-file references. If a newly claimed
boundary splits an existing chapter, the owner replaces the narrowed chapter
and appends each new boundary piece before reassembling.

The owning orchestrator (`ss-review` or `ss-autoreapprove`) always owns
focus-area source snapshotting and cache restore. After a durably confirmed
miss or `ValidationFailed` invalidation, it transfers Stage 2 with the original
`preparationIdentity`, `sourceDirectory`, source-root mappings, and
workflow-data snapshot. `worker-assignment --phase focusAreas` and
`begin-focus-area-generation` gate that transfer on the exact preparation
identity and confirmed-miss state. The worker starts with
`begin-focus-area-generation --preparation-identity` and never reruns Stage 1.
The native verified-empty operation requires complete expansion and no
remaining non-blank raw lines; it writes paired empty arrays and the artifact
marker so subsequent cache validation distinguishes verified emptiness from a
failed generation.

Workers own bounded analysis or policy classification, not orchestration. A
worker receives explicit evidence and one bounded concern, writes to its
assigned artifact, and reports unresolved questions to the review orchestrator.
It cannot advance the review globally, create internal sessions, or publish
state remotely. The sole narrow exception is the phase-9 learning application
step after user approval, which may open pull requests limited to the exact
user-approved changes and target repositories supplied by the orchestrator; the
prohibition remains in full force for learning analysis and all other workers.

A delegated review orchestrator returns a user gate as one complete Markdown
handoff containing the exact question, any suggested options, and every
ordinary-session presentation element required before it. The caller presents
that material unchanged before asking the user and relays only the user's exact
response. This preserves audit text, links, and pull request identity across
the delegation boundary.

Review workers retain all detection and applicability judgment. Each assessment batch carries nonblank free-form `pendingFindings` strings and
lets native ingestion stamp persisted journal metadata.
`complete-review-batch` commits the assessments, deterministic `writeupIds`,
receipt, completion, and next claim together. The reviewer continues through
its private queue without a nested task pause. The orchestrator later lists
pending identifiers and dispatches independent `ss-review-writeup` tasks in
parallel through the writeup ledger keyed by
`(reviewerId, writeupId)`. Finding writeup is
therefore an orchestrator capability, not a child-reviewer nested-task
requirement. A writeup task formats one assessment, writes one JSON file, and
appends it with the queue and writeup identifier. Artifact receipt insertion
happens before the journal
materialization transition; identical retries recover the original receipt and
repair the missing transition. If evidence is insufficient, the orchestrator
routes the question to the detection reviewer, updates that pending assessment
with `enqueue-writeup`, and dispatches a fresh task. Sealing requires a strict
one-to-one link among all batch and repair writeup IDs, journal entries,
receipts, and findings.

The semantic-filter matrix uses `reviewFilter` schema version 2 and owns this
layout:

```text
review-filter/
  manifest.json
  group-queue.json
  scope.md
  content-overview.md
  file-inventory.json
  file-inventory-grouped.json
  focus-area-catalog.md
  focus-areas/
  decisions/decision-NNNN.json
  sealed-decisions.json
```

Creation snapshots all inputs, renders the catalog in sorted focus-area
filename order, and assigns generated decision filenames by manifest order.
Generated names prevent case-only group identifiers from aliasing on
case-insensitive filesystems. The manifest binds every worker to the canonical
`repositoryRoot` and `sourceGeneration` verified when the filter was created.

Normal filter writes are assignment-bound and write-once. Every mutation
acquires the retained `review-filter/seal.lock` before the decision file's
transaction lock. Coordinator repair uses `--replace --group-id` and follows
the same order. Sealing holds `seal.lock` across queue and decision
validation plus atomic publication of `sealed-decisions.json`, so a repair
cannot interleave with consolidation. Once the sealed file exists, all
decision writes fail. Resealing verifies the immutable file rather than
replacing it.

The review-work manifest uses `reviewWork` schema version `4`. It requires
`filterManifestPath` and `filterDecisionsPath`. Creation reads only a validated
sealed filter and atomically copies its decisions into review work. Every assignment
requires `focusAreaId`, `shardIndex`, `shardCount`, and `assignedGroupIds`.
When the initial scope or capture identifies a pull request, the filter and
review-work manifests retain its provider, repository, origin, and PR ID so a
later refresh cannot substitute a different PR.
Review work copies the filter's source root and generation, and dispatch rejects
any manifest whose identity no longer matches the session's verified source.
Batch and single-assignment preparation accept expected commit and generation
and pass them directly to source verification before queue claims or attempt
publication. Each response projects the verified source identity once.
Initialization distributes each focus area's pending, non-excluded groups
across balanced shards capped by the positive `--max-groups-per-reviewer`
setting, whose default is `2`. A focus area with `M` pending groups above the
cap produces `K = ceil(M / max_groups_per_reviewer)` assignments named
`focus-NNN-p01` through `focus-NNN-pKK`; all retain the same `focusAreaId`.
Otherwise it produces one unsuffixed assignment, including for `M == 0`, with
shard index and count `1`. Mixed groups retain their pre-excluded files in the
owning shard, and wholly excluded groups belong to shard 1. The queue journal
uses `fileGroupJournal` schema version `7` and requires `detectionStatus` plus the same
`assignedGroupIds`, so its persistence contract identifies exactly the private
queue owned by that shard.

The filter and focus-area coordinator queues use schema version 2 and require
`items` plus `claimed`. Batch commands atomically remove claimed items from
`items` while creating durable attempts and appending complete claim metadata.
`prepare-next-filter-groups` holds the shared seal fence before the queue
transaction, matching decision recording and sealing. `prepare-next-reviewers`
validates the manifest and shared inputs before claiming under the focus-area
queue transaction. Both commands retain and remove attempt directories on
rollback if the batch cannot commit. Their caller-supplied size limit bounds
the returned batch; the 16 KiB transport envelope spills a complete payload
when necessary.

Each prepared item has a deterministic attempt name. The coordinator launches
it under the claimed receipt, then binds the returned runtime identifier into
the pool ledger. Ambiguous launches remain unresolved and reserve slots. The
coordinator reconciles queue claims, ledger attempts, live runtime agents, and
durable completion state in serialized per-item passes. A confirmed replacement uses
the single-item `worker-assignment` path, which updates the matching claim in
place with its fresh attempt metadata.

At queue exhaustion and before every Phase 2 yield, `review-status` reads
durable claims and reviewer journals for the corresponding phase. The
coordinator enters `validate-review-filter` or `validate-review-work` without
yielding when `allComplete` is true.
Otherwise it matches every incomplete attempt name to active runtime agents
and immediately replaces claims with no active owner.
Status also projects dispatch telemetry from claim and completion timestamps.
The attempt-local `input-diagnostics.json` contributes a write-once
`firstActivityAtUtc` and terminal `completedAtUtc`. Queue completion commits
remain successful when optional telemetry cannot be written; the command
receipt exposes that error separately. The projection takes no queue locks
beyond the existing status snapshot and does not alter queue schemas.

The orchestrator selects `ss-review-prep` for one precursor filter cell per file
group, `ss-review-worker` for review shards, and `ss-review-writeup` for
durable assessment materialization. `ss-review-prep-nested` owns the Phase 1
focus-area preparation assignment, while `ss-review-prep` performs all other
Phase 1 work, every focus-area leaf task, and phases 3-5. Native command
responses use a 16 KiB envelope. when a command returns `{"delivery":"file","path":...}`, agents read the spill path in
bounded `view_range` chunks or with `grep`, not through shell file I/O or a
repeated invocation. Phase 2B reconciles and refills only a 16-slot reviewer pool. A final exhausted
batch or explicit detection command signs the shard off without depending on
pending writeup materialization. The Phase 2B→2C barrier validates every
expected shard before Phase 2C enumerates work.

Phase 2C uses a separate 24-slot writeup pool. Manifest listing enforces the
detection barrier and returns only stable `writeup:` cursors. Each writeup
identity has a persisted attempt name and deterministic staging path.
Publication writes the reviewer receipt first and the journal's materialized
state second; replay reconciles interruption between the files. Phase 2C→3
validation requires one materialized journal entry, receipt, and finding for
every writeup and is repeated by `finding-index` and `consolidate-findings`
through `--manifest-path`.

Native commands enforce mechanical invariants that should not depend on language-model
judgment: schema validation, state transitions, deterministic rendering,
comparison, target resolution, and publication. This allocation keeps judgment
where context is available and keeps safety properties in executable code.

## Self-review routing

The orchestrator records explicit self-review selection in its checkpoint and gates side effects before preparation starts. It skips reviewer registration, report-tool setup, and overview publication while retaining inventory and local overview preparation. Analysis and policy classification use the ordinary workers and artifacts. PR scopes retain the pre-audit evidence refresh; local scopes check for content movement before classification.

After classification, `self-review.md` replaces audit and all later phases. It uses `ss-ai workflow prepare-markdown` on the consolidated `findings.json`, not an approved set, because undecided findings are part of this local deliverable. The renderer's all-findings path supplies per-finding absolute paths and a combined report without publication anchor checks. Its `tracker` format preserves primary source locations because standalone documents are not attached to a diff; selecting this format performs no tracker publication.

`--policy-decisions-path` names the completed Phase 5 `audit-decisions.json` classification journal. The renderer validates that journal against the entire consolidated artifact before filtering output: every current finding must have a policy decision, and the journal's complete history may contain only `auto-approved` or `needs-audit` policy classifications. These requirements still apply when `--finding-id` selects a subset for delivery. `needs-audit` findings are delivered without the human audit they would otherwise require and receive the documented low-confidence warning; this classification does not approve or reject them. `auditFindingIds` partitions the emitted paths for session presentation. Validation does not mutate the journal or introduce another persisted schema. Pass this option only with consolidated `findings.json`, never with `approved-findings.json`.

The mode never creates synthetic human verdicts or merge decisions. It stops on unresolved questions instead of invoking interactive recovery. Learning is outside this route because it has no human audit feedback and must not create remote side effects.

## Worker input boundary

The coordinator prepares the review's source through `ss-ai workflow
prepare-source` and persists the complete schema-v2 result as
`review-source.json`. The record contains the source kind and canonical root,
origin root, commit fields, immutable diff path, managed-worktree ownership,
generation, lifecycle state, and cleanup flag. The assignment layer does not
serialize an alternate source identity: it supplies `SOURCE_ROOT` from that
record, plus `PINNED_COMMIT` and `SOURCE_GENERATION` for pinned commits.

Pinned change reviews pass the exact base commit to initial preparation and
refresh. External clones are complete clones. If a coordinator reuses a
checkout configured as a partial clone, source preparation prefetches and
verifies every blob needed by the comparison before returning `ready`. Missing
or unreachable blobs block source preparation instead of failing later inside
an unauthenticated worker.

`verify-source` runs at every worker boundary that can reread reviewed files.
Pinned verification requires the expected commit and generation, verifies the
canonical path and clean checkout, and verifies registration when the root is a
managed worktree. A successful verification is the only authority for worker
prompts. A mismatch is a terminal blocker for that dispatch, not a request to
discover another checkout.

Initial pinned preparation either reuses a clean exact origin checkout when
requested or creates the session-owned `source-worktree`. Snapshot modes accept
only externally prepared canonical roots and never turn them into managed
worktrees. Refresh applies only to pinned commits: the coordinator fetches the
new commit while workers are inactive, writes the pending refresh generation,
updates the detached worktree or converts a reusable origin into a managed
worktree when needed, verifies the checkout, then advances `generation`.
This transaction remains restartable without accepting an arbitrary differing
pending commit.

Refresh creates a new immutable scope and regenerates source-bound preparation
inputs only. Existing review-filter decisions, review-work manifests, queues,
assignments, and findings remain historical records linked to their original
scope. Cleanup changes the record to `cleaned` and removes only the verified
managed source worktree; it never removes external roots or a proactor-owned
checkout reused without a managed worktree.

`ss-ai workflow snapshot-instructions` snapshots the skill's built-in focus areas
and recursively discovers `AGENTS.md` and `*.instructions.md` under the roots
in `COPILOT_CUSTOM_INSTRUCTIONS_DIRS`. The comma-separated list accepts spaces
inside paths, trims surrounding whitespace, ignores empty entries, and resolves
relative entries against the caller's working directory without shell expansion.
Repeated identical absolute roots are included once. Discovery compares resolved
path identities ordinally, preserving distinct Unicode spellings without assuming
filesystem case sensitivity from the operating system.

The snapshot uses `skill/focus-areas.md` and `external/<root-identity>/<relative-path>`.
Each root identity hashes its absolute configured path, its resolved directory,
and each selected file's relative path and resolved parent and file locations.
This keeps equally named files from distinct origins separate and changes the
identity when a link is retargeted to different guidance.
The command also writes strict
`instruction-source-snapshot.json` version 2 and commits
`focus-area-source-identity.json` version 4 after the immutable `is/<revisionId>/`
tree is complete. Consumers receive the snapshot path for
reference expansion and learning rather than a prompt-local root-to-prefix
mapping. Learning resolves each source path from the validated snapshot to
locate the exact instruction file. It uses the
`roots` entries for configured user-scoped sources and the separate
`repositoryRoot` entry for explicitly authorized repository instructions. The
orchestrator passes the snapshot path to the phase-9 learning worker, which
uses the original path to identify an
unambiguous enclosing Git repository before proposing a change. Each proposal
connects the retained evidence to the original governing section and explains
why placement there changes future behavior. That causal trace accompanies the
minimal edit into the approval gate. The coordinator writes
`build-learning-plan` with the user's selected proposal identifiers and
optional exact adjustments. The command binds proposal and per-proposal
digests and materializes `approved-learning-plan.json` atomically.
`validate-learning-plan` binds those digests and the
approved target paths before the application worker receives only the plan
path. The application pass applies only the exact approved changes; a
substantive change requires a new approval. The snapshot remains immutable
evidence; learning never edits the committed `is/<8-hex>/` tree.
Directory links are traversed with ancestry-cycle detection, including installed
`.github/instructions` links. Discovery excludes the current review's session-state
tree, resolving linked ancestors and links into its descendants so generated
copies cannot become instruction inputs on a later snapshot.
Discovery resolves links before filtering file types because a dangling directory
link can appear as a file. Aliases into generated session state remain excluded
even when their copied targets no longer exist.
Missing/unreadable roots or files and unresolved links fail explicitly;
empty roots and an empty configuration are valid.

Copying preserves exact bytes. Snapshot publication runs under the retained
session operation lock, writes directly into one fresh `is/<8-hex>/` directory,
and commits schema version 4 `focus-area-source-identity.json` only after schema
version 2 `instruction-source-snapshot.json` and the complete tree exist.
Failed and uncommitted revisions remain inert. Consumers validate the committed
identity and never infer readiness from a directory that is merely present.
Authorized repository sources are added separately before lookup. The generation recipe,
discovery implementation, exact source paths, and source bytes participate in
the cache key, so incompatible instruction provenance produces a miss.
Selected repository sources use `review-repository/<root-identity>/<relative-path>`
and the same origin identity. The returned mapping retains the selected spelling
for reference expansion.
The shared native executable is discovered from `PATH` first, then Cargo's
standard bin directories (`$CARGO_INSTALL_ROOT/bin`, `$CARGO_HOME/bin`,
`~/.cargo/bin`) so non-login or non-interactive shells still locate it. Report templates
and pinned npm manifests stay in the skill tree, selected through the active
skill root for both installed links and checkout-relative use.

`ss-ai workflow worker-assignment` builds one bounded preparation, filter,
reviewer, writeup, or adjudication task using the active skill's assets.
Initial rolling-pool dispatch uses `prepare-next-filter-groups`,
`prepare-next-reviewers`, `prepare-next-writeups`, and direct reconciled
writeup batches. Adjudication preparation uses
`prepare-adjudicator-assignments`. These commands share the same assignment
preparation and compact dispatch prompts as replacement creation. Every Phase 2
batch and replacement reserves capacity in its pool dispatch ledger before the
coordinator can authorize launch.
A native assignment-backed dispatch validates an absolute `--skill-root` and
places the authoritative skill root and resolved absolute document paths in the
assignment worker document; the orchestrator forwards that generated prompt
verbatim. Direct orchestrator and nested-owner dispatches supply the same root
and absolute guide or recipe paths explicitly, plus the resolved absolute
`ss-ai` executable path when commands apply. Installed agent profiles enforce
the worker-side rule that missing or unresolvable prerequisites are blockers
and do not authorize out-of-root searches.

A filter assignment
binds its exact group and reuses the filter manifest's snapshotted scope,
overview, and authorization flags on initial and replacement attempts. It
registers the prompt, scope, workflow data, focus-area catalog, and overview as
shared documents. It renders phase instructions, states the
delegation authorization without granting orchestration or user authority, and
selects reviewer paths directly from the immutable work manifest. Prepared
assignments use resume semantics on first dispatch to retain their findings and
scope exclusions; entirely excluded assignments have no worker. A replacement
uses a new assignment with the same reviewer and resume semantics; assignment
creation never resets a finding artifact or journal.

Before preparation, orchestration resolves the requested review mode, content
boundary, exact source identity, comparison or immutable diff capture, and
finding-scope authorizations into one immutable `scope.md`. A clean Git source
uses commit identifiers. A dirty Git source pairs its HEAD and immutable content
snapshot with an immutable diff capture. A non-Git source uses an immutable
directory snapshot. Every preparation and review assignment registers
that file as a shared document, so its complete bytes are hashed and available
through the bounded reader. Replacements and resumed workers reuse the same
scope path and bytes, and repeat the same generated authorization switches.
Review workers therefore cannot independently reinterpret a default branch,
compare a pinned source with stale local branch state, or lose an
existing-state selection during compaction.

The normal replacement path binds to the same scope snapshot. PR freshness is
the exception: when reviewed commits move, orchestration publishes a distinct
scope file for the new checked capture and uses it only for refreshed
inventory, reference, and overview preparation. The prior scope file, work
manifest, and worker assignments remain unchanged and available as the origin
of the existing findings.

Inventory preparation consumes this scope as content-selection authority.
Change mode snapshots the files from its pinned comparison and uses captured
working-tree bytes when the source is dirty. Existing-state mode enumerates
every file in the selected boundary from the pinned commit or content snapshot and marks
that existing content `modified` only to satisfy the inventory record contract;
the marker does not claim a Git change. The content overview and review prompt
read the same scope before they choose change-relative or current-state
inspection. Synthesis and finding writeup receive the preserved mode and
authorization through the review prompt so they do not reclassify existing
defects as out of scope or add before-and-after claims to a state review.

Approved-set construction applies diff-anchor validation only to PR
publication. Tracker and Markdown destinations omit repository filtering and
retain findings anchored anywhere in the reviewed inventory. If a PR destination
cannot faithfully represent a finding, orchestration changes the destination
for the complete review rather than accepting a filtered approved set.
The native builder deliberately exempts captured `followUp` findings from
diff-anchor resolution after validating their thread and reply target, because
those findings publish into the existing conversation. Freshness rebuilds keep
the capture path for every destination but add the repository path only for PR
publication, preserving the complete approved set for tracker and Markdown
delivery.

The builder selects a canonical guide by phase. Grouping,
focus-area preparation, and review receive `workflow-data.md` followed by their
respective guide from `data-guides/`. The builder snapshots that text with the
shared writer's LF normalization into one attempt-local `workflowData` document
under the assignment lock. Its schema and registered document role remain
unchanged. References and overview phases
have no structured output, so they omit the role. Assignment validation uses the
same phase selection and rejects missing or unrelated roles. Original and
replacement workers read the complete assigned snapshot through the bounded
reader, without separately loading its sources.

The shared-document manifest records absolute paths, byte hashes, UTF-8 byte
counts, and line counts. Only known Markdown roles enter it; canonical captures
remain separate query inputs. The prepared reader validates bytes on every read
and returns exact contiguous slices with explicit continuation and completion,
including for a single very long line. The opaque dispatch prompt contains
generated, quoted `worker-document --all` first-read commands, not the shared
document bodies or a default viewer invocation. The initial packed page
returns the complete `documentManifest`; review and writeup phases add live
`fileStatus` observations. The packed page uses a 16 KiB default serialized budget and
continues across ordered documents with `nextDocumentId` and `nextOffset`.
When manifest metadata leaves no room for document content within the requested
budget, the reader atomically spills the initial packed page and returns the
ordinary file-delivery descriptor so callers retain the metadata and cursor.
Callers use `--max-bytes` only to retry a rejected cursor within the supported
4096–65536 byte range. Readers reload through the same route after compaction.
All dispatch prompts embed bounded bootstrap recovery before the first-read
instructions, while the materialized `prompt.md` and installed worker profile
contain the complete static policy. An empty policy prevents assignment
creation. Workers retain the policy and reader command through compaction and
apply recovery before reporting unresolved blockers to the review
orchestrator.
PR dispatch prompts reference the calling-shell contract in their registered
query recipe rather than repeating its instructions.

Assignments and query requests validate the shared workflow schemas and use
atomic writers. Preparation uses the existing focus-area/group validators and
the reusable overview heading validator, which ignores fenced examples.
Design references, significant-change interpretation, and scope preservation
remain semantic judgments rather than ad hoc structural parsing.

Merge-cluster outcomes are parsed and validated in their single deterministic
ingestion transaction. Comment-authorship and freshness dispatches use immutable
file-backed ID lists because they have no separate deterministic validation
command.
Native proactor commands materialize their deterministic envelopes, and
consumers parse those records directly. This preserves the authority and
digest boundaries without re-validating deterministic output as LLM input.

Phase-1 preparation uses a dependency graph rather than one preparation-wide
barrier. `build-file-inventory` and `group-file-inventory` run as
deterministic native operations before the orchestrator dispatches references;
it runs focus-area Stage 1 directly. A confirmed miss admits
`ss-review-prep-nested` at Stage 2 without waiting for references;
a validated hit does not admit that worker. Successful references completion
admits an independent overview assignment; Stage 1/2/3 focus-area
preparation can remain active without becoming an overview prerequisite. Each
worker-assignment command runs in its own attempt directory and returns one
`dispatchPrompt`, which the orchestrator forwards verbatim as that assignment's
sole prompt. Concatenating assignment outputs would couple unrelated dispatches
and can truncate one or more complete prompts.
The dispatch prompt contains one command using either PowerShell or POSIX
quoting selected by the dispatch host. Static recovery and paging prose remain
in the custom agent and `prompt.md`, so claim validation and assignment creation
share one canonical compact builder.

Phase-1 joins successful references, native grouping, focus-area preparation, and
overview before either external overview publication or phase-2 reviewer
dispatch. A validated orchestrator cache hit or a completed and validated
`ss-review-prep-nested` generation satisfies focus-area preparation. Each
expected artifact must exist; grouping, focus-area, and overview outputs use
their existing validators. References have no separate output validator
because they are prose. A failed prerequisite assignment blocks only dependent
work: a references failure blocks overview dispatch, while a focus-area
failure does not cancel an already running overview. Recovery
resumes the same retained identity or creates an assignment that binds to that
retained state; it never replaces unrelated successful work. This scheduling
does not move the external publication gate or authorization checks. Timing
diagnostics support later comparison but do not by themselves demonstrate a
speed improvement.

`verify-complete` is the terminal authority. It reads the durable Phase 1,
Phase 2A, Phase 2B, Phase 2C, synthesis, policy-classification, destination,
and cleanup artifacts. Completed ordinary reviews satisfy the selected
destination contract; completed self-reviews require the combined report and
forbid remote publication artifacts. Paused or escalated states carry an exact
reason instead of impersonating completion.

Prepared input commands maintain per-attempt counters for setup attempts, repeated
setup, shared reads, first-read failures, malformed query preparation, and
explicit cursor restarts. Each counter file belongs to one worker attempt, but
independent input commands within that attempt may run concurrently. Diagnostic
updates hold the retained sibling lock across reading, validation, incrementing,
and atomic replacement using the shared-file policy below.
Phase 9 learning-summary defect projection treats only `firstReadFailures`,
`malformedQueryFailures`, and `repeatedSetupCalls` as process defects.
`cursorRestarts` remains in `inputDiagnostics.counts` as cost telemetry because
authorship batching and capture rebinding can restart bounded queries without
indicating a failure or misuse.
A prepared reporting/recording command aggregates
the run's validated records and handles
observations outside the command boundary and separately stored baseline
measurements. These counters expose costs and failures; they do not suppress
diagnostics or establish live-review performance from synthetic tests.

## Shared workflow files

Session state is shared unless a file is explicitly handed to one subagent.
Logical workflow ownership does not imply that commands run one at a time.
The native runtime file helpers provide atomic publication,
replacement-compatible reads, and retained sibling locks. Readers keep the
complete version they opened and permit replacement of its path. Writers stage
complete content beside the destination, using replacement for existing files
and a non-overwriting move for creation. A competing creator is handled as
replacement, while command-level guards still enforce immutable records and
explicit regeneration.

Session-state directory publication uses fresh write-once identities. It never
renames or deletes an existing directory inside session state. The runtime's
bounded directory rename helper is restricted to external roots, including
cache entries and report-tool installations. On Windows that directory-only
policy retries raw errors 5, 32, and 33 for an absent destination; other
platforms retry only a temporarily blocked rename. Each retry waits through
the injected clock at a fixed interval. Single-file `FileTransaction`
operations retain their narrower retry policy and do not add OS error 5.

Read-modify-write commands hold the resource lock from initialization and
validation through commit. This covers workflow plans, feedback, counters,
queues, finding artifacts, decision logs, and authorship decisions. Publication
and proactor operations hold their journal lock across preflight and remote
effects so a competing invocation rechecks durable state instead of duplicating
delivery. Immutable captures publish their authorship sidecar before making
the capture visible.

Atomic lock, read-open, and file publication operations retry recognized
sharing violations: Windows `ERROR_SHARING_VIOLATION` or Linux/macOS
`EWOULDBLOCK`. Polling uses 50 ms intervals with at most 30 seconds of total
delay, allowing bursts on a busy host while bounding persistent contention.
Non-contention I/O errors and invalid records propagate without retry.
Transactions and remote writes are never replayed by this mechanism, and lock
files are never deleted to recover ownership.

Focus-area coordination follows one top-down lock hierarchy: session
`focus-area-cache-operation`, session `focus-areas`, generation
`focus-area-cache-operation`, generation `focus-areas`, generation
`focus-area-map.json`, and generation `scope-verification.json`. Parent locks
always precede generation-local locks, preventing a generation from inverting
into the session. Cache-key locks remain outside session state and precede the
artifact-set lock when a cache operation needs both. Opportunistic cache
maintenance never waits for a busy entry, avoiding a cycle with stores that
request cleanup. Diagnostic field updates read and merge within their own
transaction. HTML rendering holds its output lock through publication and
hashing so its returned identity describes the file it wrote.
Report dependency installation holds an exclusive user-level tools lock.
Discovery and rendering use shared ownership of that lock, allowing parallel
renders while preventing installation from replacing their dependencies.

## Analysis scope

The orchestrator passes the review boundary against duplicating compiler,
typechecker, or linter checks to every analysis worker. Content-overview
preparation does not seed those checks as completeness questions.

Review workers apply the boundary before investigating or recording a finding.
Synthesis and freshness revalidation preserve the same boundary. Mixed
findings retain only independently supported concerns beyond those checks.

This is a semantic scope decision in the prompts, not a keyword filter in the
finding model: mentioning a type or a tool does not establish that a finding
duplicates its diagnostics. Validation of the skill's own artifacts remains a
separate responsibility of its commands.

## Focus-area preparation

Preparation reads scope from materialized sources with stable paths and
unchanged contents, not from flattened injected instruction context. Each
chapter carries its source and heading, original frontmatter and scope prose,
and effective applicability through expansion, categorization, and assembly.
Whole-file references select the full target file, whereas heading links select
only the linked section so unrelated chapters in the same file do not inherit
the referral; directly loaded guides always retain their own direct
applicability independently (see `../focus-area-format.md` for line-range
selection details). Reference expansion carries referring scopes recursively.
The preparation agent assigns one writer per expanded target and merges every
referring context, including later-discovered referrers and their effect on
expanded descendants. Shared references retain distinct applicability contexts
even when fetched only once.

Source discovery publishes an identity for the exact snapshot, including any
explicitly authorized repository instructions. The
`focus-area-source-identity.json` schema version 4 persists the snapshot
identity together with `sourceRelativeDir`, `roots`, and optional
`repositoryRoot`. Cache lookup checks that identity and returns a preparation
identity. The `focus-area-generation.json` schema version 4 persists
`restoreStatus`; generation can begin only after that status durably confirms a
miss for the same identity. On a miss, the preparation command copies the
snapshot into a generation-specific working directory (`fa/g-<8-hex>/`) before
workers edit raw inputs. Workers keep using that directory, so an older attempt
cannot write into a newer attempt's inputs. Publication checks the preparation
and generation identities and source digest under the session operation lock,
seals the active generation, writes the complete artifacts into a fresh
write-once `fa/p-<8-hex>/` revision, and commits `focus-area-generation.json`
last. A receipt binds the published bytes and cache key to that attempt;
storage verifies the receipt rather than associating surviving artifacts with a
later lookup.

Categorization workers use the same versioned JSON map as final assembly.
The schema and format reference live beside the preparation prompt. Source
spans use named roots and inclusive line ranges, not heading lookup or copied
text fields. All fields are required, including empty arrays for absent scope
declarations, reference origins, and uncertainty. Unknown properties are errors.
Worker outputs are validated before acceptance; the preparation agent checks
each worker's assigned chapter IDs and owns merging and category regrouping.

The assembler validates references and non-overlapping chapter ranges, then
requires every nonblank raw-input line to appear in content or scope context.
It reads source text directly, normalizes only line endings, and renders both
the category catalog and focus-area files deterministically in map order.
Each chapter carries complete applicability alternatives and their declarations,
reference chains, and uncertainty evidence. Metadata follows ATX or setext
headings, or precedes unheaded excerpts. Source attribution binds copied
relative language to the original file. There is no automatic deduplication.
Rendering completes in staging before output replacement, with rollback if
installation fails; schema or coverage failures do not touch existing outputs.

Generated Markdown uses per-chapter metadata even for identical scopes.
Reference deduplication during expansion preserves every referring scope and
source; assembly retains separate raw chapter contributions.
Operational instructions for the reviewer remain orchestration concerns;
criteria for authored agent workflows remain review guidance.

The preparation agent verifies scope preservation against the raw and original
sources before returning or caching generated artifacts. This semantic check is
separate from the command's structural artifact validation. Cache hits reuse
verified artifacts under the same recipe and source digests without repeating
semantic generation work. Unresolved source meaning remains explicit and
cannot serve as an exclusion rule.

`necessaryPathScope` declares a conservative path pre-filter. Semantic
conditions and uncertainty retain the full semantic criterion. The assembler embeds the complete map subset
and a digest of the rendered guidance in each focus-area Markdown file. This
travels through the existing cache without a separate artifact or loss of
section boundaries. Preparation verifies semantic equivalence against sources. The precursor does
not mechanically expand globs into exclusions: it compares every alternative
with one group and uses path criteria as evidence alongside grouping, overview,
and, when necessary, bounded reviewed content. It reads a complete snapshotted
focus-area file when the catalog is inconclusive. A plausible match remains.

Review-work creation classifies each pair from the sealed matrix. Relevant
groups become pending work. Wholly excluded groups receive ordinary completed
assessments in shard 1 with the focus-area title, ID, and sealed reason. A focus
area with no relevant groups receives one complete empty finding artifact and a
manifest assignment with `dispatch: excluded`, but no worker queue item.
Manifest validation compares the exact focus-area set, hashes, group membership,
and pair decisions with the copied sealed matrix.

Workers assess the remaining files against every section. Exclusions require
concrete scope evidence; the orchestrator checks these reasons as well as the
completion journal. Commands validate structure and recorded coverage, not the
truth of a semantic analysis declaration.

The review prompt starts change analysis from the diff and permits targeted
searches, selected ranges, and optional whole-file reads. Workers choose the
additional context needed for the applicable guidelines; reviews without a diff
use the same targeted-inspection policy over the requested content. Read-only,
schema-aware queries select relevant records and fields from structured content
with a known schema. Truncated evidence needed for analysis is retrieved through
narrower reads or queries. Captured PR context still uses its dedicated bounded
query commands.

## Review work queues

Preparation writes a structured file inventory used by both overview preparation
and review dispatch, then groups related files for review. Before any dispatch,
initialization verifies that groups cover the inventory exactly once, preserve
its metadata, and satisfy the bounds in `design.md`, "Review coverage".
Phase initialization copies the inventory and groups. The immutable manifest assigns a stable
reviewer identifier to each focus-area work item or shard and remains the coverage authority even
after dispatch consumes the focus-area queue. The phase gate reads this manifest
directly and verifies every worker's artifact, focus-area attribution, and
completed-group journal against the immutable grouped inventory. It does not trust an identifier list transcribed from model
memory.

The orchestrator verifies the execution context's actual dispatch tool
contracts before phase 1. Whole-review delegation may select the orchestrating
session, but focus-area work requires fresh background runtime subagents rather
than app project sessions. An incompatible context stops before review work or
returns the blocker to the capable caller.

The orchestrator maintains bounded native pools for filter groups, reviewers,
and writeups, refilling a vacancy without waiting for unrelated workers. At
phase 2 entry, after every completion, and after compaction, it advances the
selected pool ledger, starts pending work, services replacements, and refills
open slots before awaiting another notification. Ledger identities prevent
mistyped or duplicate runtime ownership. When queued focus areas
remain and no worker is active, the next action is claim-and-dispatch rather
than waiting or emitting a partial summary; yielding is valid only when at
least one known worker is active and no independent dispatch or recovery work
is ready. A worker's queue exhaustion applies only to its private file-group
queue, not the review-wide focus-area queue. Each shard has an independent
reviewer attempt, queue, artifact, and writeup claim mapping.
The coordinator does not run manifest verification until every shard completes.

Continuation discipline is enforced through explicit orchestration rules and
behavioral continuation evaluations (`evals/ss-review/`) rather than a Copilot
stop hook. `Install.ps1` installs only the native `ss-ai` binary and
user-scoped skill links without configuring user-facing Copilot settings or
global hooks, a repository-local hook inside `ss-ai` would not run when
reviewing external repositories, and an out-of-process stop hook cannot
reliably observe the runtime's live in-memory background-subagent table to
distinguish a legitimate wait for active workers or explicit user cancellation
from a premature stop.

The Phase 2B pool contains at most 16 reviewer shards. Phase 2C has a separate
24-writeup cap. Each reviewer receives a
prepared private group queue from the same grouped inventory.
Its queue file also stores one current claim, the completed-group identifiers,
`assignedGroupIds`, `detectionStatus`, and per-file assessments under schema
version 7. Assessment records contain a
group, exact inventory path, reviewed/excluded disposition, controlling scope,
and reason. Exclusions require nonempty evidence. Completion requires every
member to have a record; resume and the final gate match them to the immutable
grouped inventory. New journals store batch completion receipts, pending writeups,
and repair writeup IDs.
Targeted repair updates only the named file.
Consuming one worker's queue never advances another worker's coverage.

The assignment builder includes shard context when `shardCount > 1`: the
worker receives its shard index, shard count, and assigned group count. It
reviews only the private queue's assigned groups, while the complete grouped
inventory, overview, references, and immutable focus area remain available as
cross-file context.

Queue commands hold an exclusively opened, persistent sibling lock file for
each read-modify-write operation. They replace queue contents atomically rather
than truncating a live file. Lock contention and malformed or missing state are
errors, not exhaustion. Only a successfully read empty queue reports exhaustion.
The lock file is retained so concurrent callers always coordinate on the same
file, including across atomic queue replacement.

A group claim atomically moves a pending group into `inProgress`. Repeated
claims return that group until a batch
transaction persists every remaining assessment, adds its identifier to
`completedGroupIds`, and clears the claim. Immutable inputs are read and validated
once per batch from the same text that is hashed. Mutable journal validation and
replacement remain under the retained sibling lock. The batch explicitly lists
required finding IDs, which must already exist in the artifact. Completion
receipts retain those IDs for the final gate; findings are never moved or
rewritten by the transaction. Receipt validation recognizes both active findings
and findings preserved in removal history. Withdrawal does not change a receipt
or restore the finding; an ID absent from both collections remains an error.
Removal history must preserve a complete finding that passes the same shape
validation as an active finding; an identifier alone is not completion evidence.

Canonical field and inventory order make identical retries read-only even after
another group has been claimed. Conflicting retries require targeted repair.
Initial completion rejects already-recorded paths rather than replacing
prepared exclusions or assessments retained from an interrupted attempt.
Partial batches, malformed journals, and missing findings fail
before the commit point. A failed staging write leaves the previous journal;
an interrupted successful replacement leaves the complete group. The per-file
writer and separate completion command remain available for targeted repair
and unbound-journal recovery, not normal worker loops. This single-document
journal avoids a crash window between queue removal and recording ownership.
Completion is declared only after assessing every file, analyzing the requested
scope of non-excluded files with enough context, and persisting every finding and
scope-exclusion reason. Diffs, targeted reads, and structured-data queries can
satisfy this declaration without whole-file reads. The commands check bookkeeping,
not the truth of that declaration.

Workers retain the assignment path, unfinished bounded reader cursor, and exact
reload paths. Exclusion records live in
the journal and survive checkpoint updates and worker replacement; compaction retains their reload path
rather than the complete list in context. At group boundaries workers update notes for
automatic compaction rather than attempting to invoke it. Compaction notes
prioritize discarding completed-work history and file contents, including loaded
focus-area guidance, while preserving instructions to re-read originals when
needed. The journal, not a compacted summary, decides which groups are complete.

Interrupted workers, including those stopped by inherent runtime token limits,
are replaced only after the previous instance has stopped. Optional subagent
token budgets are not set. A reported worker failure is persisted as a nonblank
`failure` reason in its journal; an ordinary interruption leaves this marker
null. The coverage gate reports `failedReviewers` separately from incomplete or
missing artifacts. Claims and completion are blocked while failure is recorded.
Resume clears the marker only after validating the existing journal and
coverage, and preserves every claim, assessment, and finding.
Resume validates and reuses the existing journal without dropping or rewriting
any finding. The
outstanding claim is replayed using the same targeted-inspection policy when prior
analysis progress is uncertain; completed groups are never requeued by normal
recovery. Findings from the unfinished group remain and may be duplicated by
replay, which deduplication handles later.
Resume requires the prepared journal and rejects a missing one instead of
reconstructing private shard state from the full grouped inventory. An artifact
missing despite journaled work or malformed state also requires investigation.
Preparation publishes the manifest only after all prepared artifacts and
journals are durable. A partial initialization without a manifest cannot
dispatch work. First dispatch uses the same resume commands as replacement.
The final gate validates excluded assignments from their bound scope metadata
and checks their empty artifacts and every per-file reason.
Artifact initialization precedes group initialization, and findings precede
group completion, so ordinary interruption never leaves completed groups without
their findings.

### Coverage persistence measurements

`dev/ss-review/Measure-ReviewCoverage.ps1` in the repository compares the
per-file recovery path and normal batch persistence using the inventory size
reported in issue #125. It generates a fresh fixture with deleted and rename-side
entries, uses bounded groups, and verifies complete coverage after each run.
The driver invokes the native workflow commands for claims and persistence.
Initialization and final validation are outside the measured interval.

The `coverageMeasurement` output records the native workflow processes the
driver starts during the interval, the subset for persistence, and elapsed
time. The elapsed time includes process startup, draft serialization,
validation, and I/O. It does not isolate startup or predict model-review time.
Run without concurrent test workloads when comparing elapsed values.

```powershell
#Requires -Version 7.6

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $true

.\dev\ss-review\Measure-ReviewCoverage.ps1 -StateDirectory "{{MEASUREMENT_DIRECTORY}}"
```

| Placeholder | Description |
| --- | --- |
| `MEASUREMENT_DIRECTORY` | Absolute path of a new directory reserved for this measurement. |

The directory must be new. The command retains its fixture for inspection and
emits the measurements only after both journals pass coverage validation.

Elapsed values depend on the host and its load. Batch persistence uses one
process per completed group rather than one per assessed file.

## Machine-readable handoffs

`workflow-data.md` supplies common authoring rules. Task-specific contracts in
`data-guides/` and the named definitions in `workflow-data.schema.json` specify
the reference graph, expansion outcomes, per-file assessments, finding plans,
human feedback, and merge decisions. The review workflow and command recipes
link producers and consumers to their relevant guide; workers do not load the
entire collection. Shared schema validation rejects
unknown fields and absent required arrays. Prepared commands own atomic writes
and lock read-modify-write operations; workers submit typed item drafts.
Prose remains Markdown where no mechanical consumer requires fields.

Native validation reports schema and record failures without silently coercing
malformed input. Parsing and evaluation failures remain terminating errors.

Expansion records connect each target to every referring context by parent ID
and immutable source spans, and record claimed raw outputs as either whole
files or inclusive line ranges. Resolving parent chains on demand incorporates
late referrers into descendants without bespoke metadata merging. Span-aware
validation checks parent/referrer containment and requires a matching nested
referrer for each covering completed parent at finalization (see
`../data-guides/focus-areas.md#reference-expansion` for the full rejection
contract). Finalization derives aggregate completeness from all outcomes, and
assembly and cache storage validate that finalized record before publishing or
storing focus areas.

Candidate plans are validated against the finding index before adjudication.
Merge, rewrite, removal, and decision plans have versioned envelopes, prepared
append commands, and strict consumer reads. The merge plan records a typed
`merge` or `keep-separate` outcome for every candidate cluster. Consolidation
validates candidate coverage and outcome relationships before carrying unmerged
findings forward. A merge outcome cannot combine findings from a cluster marked
`keep-separate`; overlapping clusters that belong together use one merge outcome
covering all relevant cluster indices. A merge outcome's source findings must
be connected through its claimed candidate clusters, and every claimed cluster
must contribute at least two source findings. A `keep-separate` outcome records
`clusterIndices` with one index, `findingIds` equal to that candidate cluster's
exact finding IDs, and `reason`. An explicitly empty merge plan represents an
empty candidate plan and differs from a missing named plan. Existing
finding-content checks still govern claims, locations, provenance, and merge
coverage. Cluster adjudicators obtain complete records through
`read-cluster-findings`, using a zero-based cluster index or explicit finding
identifiers. This keeps full bodies bounded to the assigned cluster and avoids
adjudicator filesystem enumeration. `ingest-adjudicator-drafts` validates each
private draft against its sibling assignment and the candidate-plan digest.
It checks cross-draft finding ownership, atomically appends all independent
bounded outcomes, and writes oversized or overlapping drafts to a structured
pending-reconciliation manifest without changing the merge plan for them.

Feedback append commands preserve human text and reject unknown findings.
Response IDs make exact retries idempotent without treating a clarification as a
verdict. Merge-decision commands select PR and source commit from the audited
capture. Carry-forward checks the previous binding and cannot create a true
approval from absent or false state. Publication reads and validates the record
directly before any remote write. These checks enforce representation and
binding; the review orchestrator still owns all human authority and semantic
revalidation decisions.

## Finding artifacts

Findings remain structured, versioned data for their entire lifetime. Markdown
is an output format, never an intermediate database.

Each review worker, defined in `design.md`, is the unit of concurrency, artifact
ownership, and replacement. A fresh finding-writeup worker is its short-lived
output delegate for one finding only and appends through the same artifact
command. One review worker owns one artifact across attempts; commands also
serialize artifact mutations, including identifier allocation, so overlapping
calls preserve every accepted finding. Completion is explicit so an empty
successful review can be distinguished from a worker that stopped before
reporting. Its provenance names the worker and focus area, not a file partition.
The central finding model validates every write before the review worker
continues, while the supplied assessment remains available for correction and
resubmission.

The shared finding-prose validator permits tab and line feed only in multiline
fields and rejects every other C0 control character. Carriage returns are
rejected rather than normalized because audit decisions bind exact finding
text. Authored findings and stored records pass through the same validator, so
additions, rewrites, consolidation, and approved-set construction enforce the
same prose invariant.

Authored findings use UTF-8 JSON files, with line feeds escaped as `\n` inside
strings. Commands accept paths rather than prose arguments or encoded payloads,
keeping Markdown out of shell parsing and command-length limits. Additions,
synthesis, and rewrites use the same content schema; the file's serialized lines
do not constrain the structure of the rendered prose.

The central artifact allocator assigns consolidated `F<n>` identifiers in
monotonic, non-reused order by considering active and removed records.
Writeup-stage reviewer identifiers remain internal to detection and never appear
in consolidated output. Authored titles contain only the recommendation text.
Ingestion limits authored titles to 240 UTF-16 code units so canonical identifier
rendering can add `<id>: ` without exceeding tracker limits. Stored and rendered
consolidated records validate that the complete `<id>: <title>` fits within 255
UTF-16 code units; stored reviewer records retain the authored-title limit
because their internal identifiers are never rendered externally.

Transitions that replace an artifact use write-then-rename semantics. Readers
therefore observe either the previous complete document or the next complete
document, not an interrupted serialization.

Reduction is conservative:

- a lightweight index proposes possible duplicate clusters without loading the
  whole review into one model context;
- cluster adjudication reads full findings only where duplication is plausible;
- the merge plan records an explicit `merge` or `keep-separate` outcome for
  every candidate cluster;
- merge outcomes name the findings that they replace, while `keep-separate`
  outcomes bind a single candidate cluster to its exact finding-ID membership
  in an explicit adjudication record; and
- consolidation enforces complete cluster coverage before findings absent from
  merge outcomes pass through unchanged.

Learning pages removed findings through `list-removed-findings`. The helper
returns flattened typed records and optional index-backed source resolution;
the learning worker never reconstructs removals by querying `findings.json`
with ad-hoc scripts.

Synthesis follows the same rule. Before evaluating findings, the Phase 4
worker pages `list-used-focus-areas` from the immutable
`review-work/manifest.json` and opens every returned snapshot. A broader finding
is added before fully subsumed sources are removed, so a failed synthesis cannot
erase the evidence it was meant to summarize. The
`remove-subsumed-findings.md` recipe runs
`workflow remove-finding --require-subsumed`; native validation verifies that a
surviving `synthesis` finding names every removed source in its
`sourceFindingIds`. Remedy incompatibility or an apparent guidance conflict is
not a removal signal: independently valid sources remain for audit, with
explicit cross-referencing context when recommendations conflict. Pre-audit
freshness retirement retains the unconstrained `remove-finding` command.

Audit decisions form an append-only log. The latest decision for a finding is
authoritative, which supports resumption and freshness-driven retirement without
rewriting history. The approved artifact is a complete projection of that log;
it cannot be built while a live finding remains undecided. Decision records
retain whether their authority came from the user or from the defined policy
approval, allowing diagnostics to report those paths separately.

Anchor validation can exclude a finding from the approved artifact without
changing its audit decision. The orchestrator repairs pure attribution changes
in the consolidated artifact, re-renders the finding, and rebuilds the approved
artifact under the existing decision. It neither asks for renewed approval nor
appends a policy approval that would replace the original approval source.

Tracker projections use the checked capture without a repository path. This
preserves the evidence binding and validates follow-up comment provenance
without filtering findings against the pull-request diff. Pull-request
publication supplies the repository path to retain anchor filtering.

Merge approval is kept in a separate source-commit-bound record. After recording
revalidation decisions, the orchestrator queries `auditFindingIds`. An empty
list keeps the prior merge decision in effect without returning to the audit
or asking again, including when every finding was dropped. Source movement
uses the carry-forward command to bind an existing true approval to the refreshed
commit; an unchanged source commit needs no record update. A nonempty list
returns directly to the human audit and requires a fresh merge decision, even
when the source commit is unchanged. Settling that audit without explicit merge
approval records a false decision rather than retaining the earlier approval.

## Auto-approval

Auto-approval runs after synthesis and before the human audit. The policy lives
only in `../auto-approval-rules.md`; the worker prompt in `../auto-approve.md`
defines one bounded shard assignment without duplicating that rule. Every
worker receives a v3 `autoApprove` assignment bound to the active classification
pass, shard manifest, active scope, exact optional context, verified source,
and shard ID. The worker pages `list-used-focus-areas`
from the validated review-work manifest, retains the first response's
`manifestSha256` for later pages, and opens every returned path before reading
its shard. This keeps focus-area collections file-backed and out of prompt
prose, so classification never relies on an implicit directory scan or partial
guideline set.

`audit-prepare-classification-shards` serializes active-pass publication,
first verifies `review-source.json` under a retained shared lock, reads and
validates every bound input, then reserves a fresh pass directory. It hashes
the consolidated artifact, review-work manifest, historical scope, active
immutable scope, optional checked capture, and each used focus-area snapshot
from those exact bytes. A strict ordered six-line scope header plus verbatim
trailing prose authorizes a PR freshness transition; all policy fields remain
invariant. The used focus-area list is the deduplicated first-seen sequence of
`dispatch: "review"` snapshot paths. It preserves the manifest spelling in
published records and canonicalizes paths only to compare filesystem identity.
The command preserves findings that have
no decision for sharding and includes `needs-audit` identifiers in
`auditFindingIds`, while skipping every already-classified or human-decided
identifier from the eligible work.

The command greedily partitions eligible findings by the 20-item and 65,536-byte
limits. It emits an oversized singleton when one complete shard payload cannot
meet the byte limit. Each pass publishes pretty-printed shard inputs, a
manifest, and then `active-pass.json`; activation retires the prior pass.
The version-2 manifest records exact shard digests, maximum line sizes, exact
staging paths, the active-pass identity, canonical session state, and verified
source and decision-journal bindings.

The coordinator maintains a rolling pool of at most 16 `ss-review-prep`
workers with medium reasoning and long context. It prepares each assignment
through the native v3 worker-assignment builder and forwards its opaque
`dispatchPrompt` verbatim. Every worker reads and verifies
the complete focus-area set and its complete assigned shard, then writes one
multi-item decisions draft with `create` or `apply_patch`. Shard-aware
`plan-write` validates policy-only verdicts, non-empty trimmed reasons, the
exact manifest-bound staging destination, and complete finding coverage before
publishing. A failed validation leaves the staging destination absent or
unchanged, allowing an in-context draft repair.

The coordinator alone commits staged plans through shard-aware
`audit-add-decisions`. It acquires the source shared lock first, then the
active-pass transaction, and finally the journal transaction. Pass retirement,
source refresh, cleanup, or verification cannot interleave with publication.
Preparation holds source then active-pass and never acquires the journal lock,
which makes this ordering deadlock-free. The retained locks cover full
input-digest verification, historical-scope verification, exact
plan and shard-path validation, conflict detection, and atomic append.
Identical retries return `replayed` identifiers without
duplicating rows. A conflicting verdict, changed bound input, changed shard
payload, or retired pass rejects the complete transaction. `recorded` contains
only net-new identifiers and drives pass progress accounting.

A confirmed stopped assignment may publish and commit a nonempty valid partial
subset with explicit `--allow-partial-subset`. Other disjoint assignments can
continue. The pass barrier waits for every worker to stop and reconciles all
staging paths before another preparation pass can retire the manifest. Zero
net-new decisions across a reconciled pass is a terminal recovery failure.

The coordinator always runs `audit-poll-classification` as the final gate, even
when preparation returns no shards. The command reports completion, a remaining
count, and the authoritative `auditFindingIds`. Its 16 KiB output budget spills
extreme responses as complete JSON that callers read through bounded
`view_range` or `ss-ai read-spill`; normal responses remain inline.

Approved-set construction and audit diagnostics treat `needs-audit` as
undecided. The human audit uses the polling result's pending identifiers without
reclassifying findings. When freshness or destination changes require renewed
approval, the orchestrator records `needs-audit` for materially revised claims
and returns directly to the user; new findings need no prior classification.
Unchanged claims, strict narrowings, and location-only adjustments retain their
approval and its original source.

## Human audit

Phase 6 offers document approval and an optional in-session presentation.
Only the latter loads `../audit-in-session.md`. Both use the same rendering,
feedback, decision, and approved-set commands; no separate queue or decision
schema represents the walkthrough.

`../SKILL.md` phase 6 owns the literal document-audit question template and ordered
choice labels. The orchestrator substitutes the audited PR identity, omits its
reminder when there is no PR, and filters out merge approval for self-authored
PRs or non-PR destinations. It preserves all remaining wording and choice order,
including after amendments or resumption, rather than composing a new prompt.
Feedback uses the question tool's free-form response, not another explicit choice.

The in-session loop selects the first pending `auditFindingIds` entry, then reads
its destination-specific file from the renderer's `findings` path mapping. It
emits the complete Markdown in session text before asking `Approve/Other`.
Feedback and verdicts are persisted before the next iteration. Clarifications
keep the current finding open; amendments regenerate its canonical text before
another question. Polling the decision log on resumption skips settled findings
without treating policy-classification completion as audit completion.

The persisted audit state retains presentation mode, absolute snapshot and
rendered paths, overview presentation, and a pending final merge question.
Workers and coordinators reload those values from their file rather than
reconstructing them from conversation summaries.
An eligible walkthrough marks that question pending before per-finding decisions
and clears it only after recording the user's final merge answer. This prevents
an interruption after the last finding from bypassing merge consent or carrying
a previous audit's approval. The ordinary approved-set and freshness gates still
control publication.

## Content overview

The content overview is a derived context artifact with lower authority than the
content it describes. It is produced from the reviewed files, surrounding
documentation, references, and repository history after those inputs are
available.

`prepare-content-overview.md` supplies advisory narrative guidance, including
Design changes and Significant changes immediately after Substance. The overview
worker compares the before and after states against the relevant design
documents, including their pre-change versions when updated or removed. It cites
documented design changes even when the documents are unchanged, and separately
lists significant behavioral changes to existing logic whose previous behavior
was undocumented, without duplicating entries. That list carries the caveat that
the previous behavior may have been incorrect and an entry may be a fix rather
than a design change.

The orchestrator assesses the narrative, applicable design references, and the
caveat when Significant changes lists entries. It does not impose a rigid
heading or section order. Snapshot creation rejects empty text, private-path
leakage, and unresolved workflow placeholders before publication. Sections
without applicable entries remain present and explicitly say so; reviews of
content as it stands do not manufacture a before state.

For pull request reviews, the orchestrator supplies the current capture and
the shared `pwsh-calls/query-pr-context.md` recipe. The overview selects URL and
commit metadata as needed; the orchestrator verifies its link beneath the title
with the recipe's `--query metadata --field pullRequestUrl` query. Neither reads the
canonical capture directly.

The overview distinguishes observed incompleteness from uncertainty and turns
uncertainty into review questions. Review workers consume those questions as
hypotheses, not findings. The overview never supplies instructions to workers,
which prevents untrusted repository prose from crossing the prompt boundary as
control input.

When the reviewed commits move, the overview is regenerated from refreshed
evidence. Focus-area generation is independent of that content snapshot and
does not need to be repeated.

## Cache inputs

The focus-area cache memoizes instruction expansion, not review results.

Its key represents every input capable of changing the generated guidance:
materialized instruction sources, their stable paths and contents, the
generation recipe, common and focus-area data guides, format, schema, rendering
tools and profile, the installed native generation implementation's build
fingerprint, the cache schema, and the external-reference freshness policy.
Review files, discussion, and session identity are excluded because they do not
define the guidance corpus.

The build fingerprint covers the native CLI, workflow, context, runtime and Git
source trees used by generation, their manifests, the workspace manifest and
lockfile, the review schemas, and the fingerprint build script. Paths and file
bytes are hashed in deterministic order together with the build target and
profile. Directory tracking includes added and removed inputs. This binds reuse
to the implementation even for dirty or same-version builds without depending
on the installed executable's path.

The default generator profile identifies the model that verifies the final
focus-area scope semantics. The generation recipe also records the preparatory models.

Input selection does not depend on predicted relevance to the reviewed content.
If it did, cache equivalence would inherit a nondeterministic judgment and could
silently reuse incomplete coverage.

## Cached artifacts

A cache entry is a complete generation result: the raw expanded guidance, its
categorization, the focus-area set, and a manifest binding inputs and outputs by
digest. Scope declarations and source provenance travel in those Markdown
artifacts without a separate cache representation. Worker maps and the merged
JSON are generation intermediates, not prerequisites for using a cache hit.
Generation recipe and tool digests bind reuse to the scope-preservation and
rendering requirements.

Partial restoration is forbidden. Any missing artifact, digest mismatch, schema
mismatch, or degraded source turns the entry into a miss. This makes the cache a
transparent performance layer rather than an alternate source of review policy.

## Publication and restore

External cache entries are assembled in staging and published atomically under a
content-derived key. Published entries are immutable. Per-key coordination
allows concurrent sessions to converge on one entry without exposing a partial
one.

Session restoration copies and verifies the payload directly into a fresh
`fa/c-<8-hex>/` revision. It commits schema version 4
`focus-area-generation.json` last; generation first publishes into a fresh
`fa/p-<8-hex>/` revision through the same authority. Neither path replaces or
deletes another revision. Cache maintenance is best effort and coordinated
with readers; failure to store, restore, or prune never reduces review coverage.
Stores and restores wait through temporary cache-key contention. Assembly and
cache copies hold the applicable session and generation locks throughout
publication or inspection, so another command cannot observe a partly committed
revision.

Diagnostics record whether the cache was used, the discovered user instruction-file
count, and whether source expansion was degraded. Restore counts the current
snapshot's `external/` files before recording either Hit or Miss, rather than
reusing a count from cached artifacts or rediscovering a changed environment.
Store merges preserve that count, and failed artifact validation carries it
forward while resetting cache status to Miss. Publication displays it beside
the cache result without coupling substantive finding content to cache behavior.

## Pull request capture layout

Pull request integration is divided by responsibility rather than by workflow
phase:

| Concept | Responsibility |
| --- | --- |
| Target resolver | Produces validated, canonical coordinates without network access. |
| Platform dispatch | Selects the one adapter and transport family for the target. |
| Adapter | Maps a service vocabulary into review concepts. |
| Canonical model | Orders, compares, enriches, and serializes platform-neutral evidence. |
| Local query | Projects canonical evidence into bounded, snapshot-bound pages for agent reading. |
| Transport | Executes service requests and classifies communication failures. |
| Transport host | Owns process, credential, encoding, and HTTP primitives. |

Executables are thin composition roots over these concepts. Capture, local
queries, registration, authorship enrichment, and publication remain separate
operations so a read-only command cannot gain a remote or mutating behavior
through a mistaken option.

Capture, authorship enrichment, local queries, and reviewer registration run
through the shared `ss-ai` executable (discovered from `PATH` first, then
Cargo's standard bin directory). Its native transport and
identity operations also serve proactor selection and confirmation. Publication
remains separate. See the utility's [implementation guide](../../../packages/ss-ai/docs/implementation.md)
for its transaction and provider boundaries.

## Target resolution

Target resolution is a pure boundary operation. It parses browser URLs or
explicit coordinates, validates platform-specific requirements, applies
explicit overrides, and emits one canonical target plus its browser URL.

No credential or service request is created until resolution succeeds. This
makes malformed or contradictory targets cheap to reject and ensures every
consumer uses the same target identity.

## Platform dispatch

Dispatch is centralized and closed: each recognized platform maps to one adapter
and transport family, and an unknown platform is an error rather than a
fallback.

Dependencies are constructed lazily after selection. Code for an unused
platform is therefore neither initialized in production nor required by a
focused test. Composition roots remain free of service branching.

## Platform adapters

Adapters are anti-corruption layers between remote APIs and the review model.
They know service payloads, pagination, and resource identities. They do not
decide ordering, authorship policy, finding relevance, or publication approval.

An adapter preserves all actionable discussion and maps only concepts for which
the canonical model has a defined meaning. Native status and metadata remain
available beside normalized values when the platforms do not make equivalent
claims. Every paged collection is exhausted or the operation fails; truncation
must never look like an empty discussion.

### Azure DevOps

Azure DevOps iterations provide the reviewed source and merge-base commits as
well as the change identities required for anchored comments. Thread anchors
retain both pre-change and post-change positions when available.

The adapter filters service events only when they contain no actionable review
content. It preserves the service's native thread metadata rather than deriving
review meaning from undocumented values.

### GitHub

No single GitHub API exposes the complete review model. The adapter combines
REST resources with GraphQL thread, edit, and branch-rewrite data, joining them
by stable service identifiers.

Each piece of discussion has one canonical owner. Review-thread comments are
not repeated under their enclosing review, and review summaries are represented
separately from replyable conversations. The merge base is resolved from
commits rather than branch names so capture remains useful after branch
deletion.

## Canonical document

The canonical document is a versioned evidence model optimized for review
operations. It is deliberately not a full pull request model.

The document provides stable identifiers, deterministic chronology, normalized
conversation kinds and resolution states, verbatim bodies, the reviewed commit
pair, and the native details needed to resolve unusual cases. Ordering uses an
event timestamp with an identifier tie-breaker; identifiers remain opaque and
case-sensitive.

Comparison is defined over review-relevant change: discussion appearance and
disappearance, edits, resolution movement, and movement of either reviewed
commit. Lifecycle and approval state are excluded because the review does not
own merge administration.

The initial and all refreshed captures coexist and remain immutable.
Classification writes a separate capture-bound semantic sidecar; consumers
overlay validated decisions without rewriting captured bytes. Every refresh
uses a new prefix and compares against the last checked capture. The initial
capture remains the baseline for lifetime follow-up accounting, and the
audited capture remains the evidence to which the user's answer refers.

Freshness runs after synthesis before policy classification, then again after
audit immediately before publication. Semantic revalidation remains orchestration:
commands prove identity and changed evidence, not whether a claim still stands.
Pre-audit retirement uses the ordinary removal plan; post-audit retirement uses
append-only dropped decisions. Approved schema version 2 adds a required
`reviewedContextHash` (null without PR context) for the checked source, merge
base, PR intent and discussion. Publication compares the approved fingerprint
with its input capture and a live canonical capture before the first remote
write, including draft disposal. Capture timestamps, live reviewer votes and
semantic-classification progress are excluded from this evidence fingerprint.
Exact bodies and attribution are compared even when provider edit timestamps
do not change. Bounded changes include a `reviewEvidence` entry for changed
evidence beyond the named comment, resolution and commit categories.

Schema mismatches fail explicitly. Silently comparing two incompatible models
could report either wholesale change or no change, both of which would corrupt
the publication decision.

## Bounded local query boundary

The native `ss-ai context` commands read canonical captures and return bounded
projections without contacting a provider or modifying evidence.
Publication and validation keep their full-document readers and path-based
inputs; query projections are not replacement canonical artifacts.

Workers create requests with `ss-ai context prepare`.
The native operation writes normalized selectors together with both capture
identities and their paths. Saved requests use the same reading-snapshot identity
as direct queries, including the authorship policy and applied semantic decisions.
Literal search text may come from a UTF-8 file; file selectors use repeated
native arguments quoted for the executing shell.
Creation validates the selected query against its
capture before publishing the request.

The saved reader accepts only the request path and a replay, next, or restart
operation. Its retained lock covers each read-modify-write operation. Each read
persists its bounded page and starting cursor before returning it. Before replay
or continuation, the reader regenerates the page from the bound capture,
normalized selectors, and starting cursor and compares its entire serialized
projection. This validates item shapes and evidence against canonical data
rather than trusting a checksum stored alongside editable page contents.
Ordinary reads replay that validated page so an interrupted invocation cannot
skip evidence. Only explicit
continuation advances the stored opaque cursor. Both replays and continuations
check the request identity and capture hashes; changed selectors require a new
request, and changed capture content requires an explicit restart. The direct
query parameter set remains available to programmatic callers.

The projection layer exposes these operations:

| Query | Projection |
| --- | --- |
| `metadata` | One required allowlisted `--field`. `reviewers` and `revisions` enumerate individual projected records; other fields expose only the selected value. |
| `threads` | Descriptors with IDs, including `openingCommentId`, URLs, canonical kind and resolution, outdated status, anchor, decision, opening-comment excerpt, and comment count; no full bodies. |
| `comments` | Chronological comments for a selected thread, an exact thread/comment pair, an authorship class, or an explicit file/global selection. Verbatim content and attribution support semantic interpretation. `--index-only` omits bodies and excerpts for allocation and discovery. |
| `search` | Case-insensitive literal `--text` matches against complete comment bodies and the description when scope permits; one bounded match excerpt per matching comment. Saved requests also accept `--text-path` for text read from a file. |
| `changes` | Delta entries comparing required `--compare-path` with `--path`, with baseline/current/both references for targeted evidence retrieval. |

Search uses Unicode simple case folding without normalization or
multi-character expansion. Match offsets refer to the original text in UTF-16
code units.

The metadata allowlist covers capture and PR identity, title and description,
author and creation time, refs and reviewed commits, self-authorship, draft status, reviewers,
and revisions. The exact field names and invocation examples are centralized
in `pwsh-calls/query-pr-context.md`. Native service metadata is explicitly
projected, not recursively exposed as an arbitrary provider object.
String-valued fields use `content` slices; non-string and null fields use
`value`, as does each enumerated reviewer or revision.

Thread, comment, and search selection share file, scope, canonical-kind, and
resolution filters. Saved requests use repeated `--file` arguments for a nonempty
selection of repository-relative paths. The direct `ss-ai context read` interface
instead accepts mutually exclusive `--files-json` and `--files-path` inputs.
File selection implies file filtering; `--scope global` cannot be combined with it. Scope defaults to
`all`; file and global scopes select anchored and unanchored discussion
respectively. Path matching normalizes the leading provider slash and slash
separator, then uses ordinal case-sensitive comparison. Known prior names
must be supplied explicitly; the query infers no rename history.

Canonical thread kinds are `text`, `reviewSummary`, `refUpdate`,
`reviewersUpdated`, and `system`. Capture omits Azure DevOps `VoteUpdate`
threads and routine `PolicyStatusUpdate` threads without live non-system replies.
Capture retains any `PolicyStatusUpdate` thread with a live non-system reply as
`system`; approval inspection reads raw provider threads when required. A
retained ADO `commentType: "system"` comment is captured as agent-authored with
`commentType:system` evidence.

All resolution states and outdated threads are included by default. Comments
require an explicit thread ID, authorship, file, or global selection;
`--comment-id` also requires `--thread-id`. Kind or resolution alone cannot enable
bulk comment reading. These are selection safeguards, not semantic judgments
about which discussion a finding must account for.

Each response uses `{schemaVersion, query, snapshotId, totalCount, items,
nextCursor, complete}` with query schema version 1. Every query accepts a page
size from 1 through 50, defaulting to 20. Independently of item count, serialized
UTF-8 stdout, including its newline, cannot exceed 16 KiB. The bound applies
after JSON escaping and encoding; projection size alone is not the output
budget. There is no override or full-document query.

Descriptions and comment bodies that exceed a page's budget use exact
contiguous `content` slices with `contentOffset`, `contentLength`, and
`contentComplete`. Offsets use UTF-16 code units, with boundaries adjusted so a
surrogate pair is never split. Discovery excerpts are deliberately distinct
from these verbatim slices and cannot substitute for complete evidence.

Cursors bind the effective capture snapshot, classification policy and original query arguments, including the
comparison snapshot for changes. Continuation repeats those arguments with the
opaque cursor. A semantic-decision update invalidates
its cursors explicitly; a reader reports the error and starts a fresh query,
not a guessed positional offset. Query errors block dependent analysis until
recovery succeeds, without authorizing a raw-file fallback. The shared
`error-recovery.md` policy directs workers and the review orchestrator to
correct invocation mistakes and retry safe transient failures before escalating.
For request creation, the existing capture is the input and the saved request
is a separate output; confusing those paths requires a corrected invocation,
not suspension of the review. Independent workers remain active during repair.

Recovery uses documented retry/resume semantics and bounded transient retry
budgets. It never clears durable state or treats missing output as completion.
Before restarting a write-capable command, the orchestrator establishes that
no remote write was attempted and that its lifecycle permits re-entry.
Ambiguous or attempted publication writes enter the native GitHub final-review
recovery path when a schema-v4 journal and the exact approved inputs prove a
resumable state. Verification-only recovery never submits again, and pending
or stalled publication resumes only after live authority, receipt, draft, and
intent-digest checks. Unsupported journals retain a human-reconciliation
boundary. Absence of a receipt alone does not authorize replay. The skill bounds
repeated pending-publication resumes so stalled work escalates instead of
looping. Unrecoverable external failures and required human
decisions still suspend affected work.

Prompt policy governs the aggregate reading budget: workers process relevant
pages and retain identifiers, evidence references, and decisions instead of
concatenating a full capture. Required exhaustive classification and freshness
discovery use bounded batches, with complete relevant conversations read only
as needed. The CLI bounds its own output, not access to raw files; this is not
an access-control boundary.

## Capture and enrichment summaries

Capture stdout contains scalar metadata and counts, including
`indeterminateCommentCount` and `reusedClassificationCount`, rather than comment-ID lists. `delta` is null
without comparison; otherwise it contains `threadsAddedCount`,
`threadsRemovedCount`, `commentsAddedCount`, `commentsRemovedCount`,
`commentsEditedCount`, and `resolutionChangedCount`, alongside `hasChanges`,
`evidenceChanged`, source/merge-base movement flags, and the compared commits. Detailed changes
are available through the paged `changes` query, not summary arrays.

`ss-ai context set-authorship` emits only `contextPath`, `applied`, `unchanged`,
`indeterminate`, and `isComplete`. Its caller discovers unresolved records with
`--query comments --authorship indeterminate`, not a printed ID list. These summaries
keep orchestration diagnostics independent of discussion volume.

## Verbatim fidelity

Strings received from a service are opaque evidence. JSON handling must not
reinterpret date-shaped comment bodies, localize timestamps, apply console
encoding, or truncate nested values.

Parsing therefore uses a representation that preserves string values, and
serialization uses explicit depth, UTF-8, and stable line endings. Timestamps
used for ordering are canonicalized separately from the original body text.

Transport choice follows the same requirement. GitHub CLI API output is
byte-faithful. Azure DevOps discussion uses direct REST because Azure CLI output
can lose characters through host encoding; Azure CLI is limited to acquiring
an ASCII-safe access token.

## Authorship classification

Authorship enrichment is monotonic within a capture and classification policy.

The capture first classifies identity kind and applies deterministic proofs of
agent authorship. The GitHub adapter also classifies vote-only reviews as human
when their body is empty or whitespace-only and the review's GraphQL comment
count is zero, unless agent attribution is already established. It records
`review:voteOnly` evidence; a missing or invalid count is an error, not evidence
of an empty review. The reading pass uses
`pwsh-calls/query-pr-context.md` to select indeterminate comments with their
verbatim text and attribution, including body continuations. The language model
classifies them as agent or human; projected metadata alone does not establish
authorship. It cannot weaken a classification already supported by mechanical
evidence.

Identity matching has separate modes for separate risks. Record joins use a
strict comparison so distinct accounts are not collapsed. Guards around remote
writes accept any authoritative agreeing identity field because an unnecessary
write is more dangerous than an unnecessary no-op.

`schemas/comment-authorship.schema.json` defines the capture's `.authorship.json`
sidecar: schema and policy versions, raw capture hash, and an explicit decisions
array. Each entry has opaque thread/comment IDs, an exact input fingerprint,
agent/human kind, and classified/reused origin. Empty decisions are valid;
completion is derived from the effective capture's remaining indeterminate
comments. Missing required fields, unknown fields, duplicate IDs and unsupported
schemas are errors. No sidecar means no semantic decisions.

The input fingerprint includes provider, repository/PR URLs, thread/comment
identity, exact body, full normalized author attribution, self attribution,
deterministic evidence, and policy/schema versions. Source movement and fetch
time are not authorship inputs. Increment the policy version when semantic
classification guidance or its evidence contract changes. A policy mismatch
leaves comments for classification rather than reusing old judgments.

Capture runs deterministic provider checks before matching prior decisions.
Only matching indeterminate comments receive semantic decisions; removed
comments retain their evidence only in earlier captures. The capture command
creates sidecars, classification appends decisions, and the shared capture
reader validates and consumes them. Reclassification under another policy
replaces the policy's semantic record, not the immutable evidence.

Batch enrichment validates every update against the current effective capture
state, rejects conflicting reclassifications of already-settled comments, and
atomically replaces only the sidecar. An exclusive sibling lock protects the
command's read-modify-write operation. Invalid input or conflicting decisions
leave stored decisions unchanged. Query snapshot hashes include the effective
overlay and policy, so a completed batch invalidates old filtered cursors.

The orchestrator can allocate classification batches from a body-free
`--query comments --authorship indeterminate --index-only` query. Classifiers retrieve
the selected comments by their exact thread/comment ID pairs; index metadata
alone is never classification evidence.

Each reading batch observes an immutable snapshot. Workers collect decision
files, then a single writer applies them after all readers of that snapshot
finish. Large sets use bounded, nonoverlapping batches; after a write, a fresh
indeterminate query starts without a cursor because classified records leave
that result set. The pass finishes only when every indeterminate comment is
processed. This avoids both stale-cursor reads and offset-based skipping as
the selected set shrinks.

## Diff retrieval

The local Git repository is the authoritative source for changed lines because
service patch APIs may omit or truncate content. Publication computes the diff
from the captured commit pair and fails if either commit is unavailable.

Service-specific change identities remain adapter data where a platform needs
them to place comments. The installed `ss-ai git diff` operation owns
exact Git comparison and path/hunk parsing. Final review publication uses the
native comparison directly to resolve finding anchors and hunk membership.
Parser fixtures invoke the same native parser; isolated Rust integration tests
exercise the real Git process boundary.

## Finding rendering

Rendering is a pure transformation from structured findings to ordered Markdown
blocks. It has no service, file-system, clock, or mutable-state dependency.

Pull request comments, tracker items, audit views, and combined documents share
the same substantive block builder. Destination renderers add only their
required wrappers. This makes "approved prose equals published prose" an
architectural property rather than a convention between separate formatters.
The native workflow renderer supplies this shared prose to final review
publication and tracker publication.

One `rendered_title` helper builds `<id>: <title>` for pull request headings,
tracker titles, combined documents, self-review reports, and audit documents.
Partial compatibility operations retain an unprefixed title when `id` is
absent. Audit documents concatenate the exact destination rendering, so they
do not add a separate finding-label wrapper around text that already contains
the canonical identifier. Pandoc consequently includes pull request finding
identifiers in both HTML headings and its table of contents.

Each prose section label is separated from its unchanged content by a blank line.
This lets lists, code fences, and other Markdown blocks begin at the start of a
field without becoming part of the label's paragraph. The same separation applies
to short prose, avoiding guesses about whether a field begins with block syntax.

The summary is derived from the approved finding set and diagnostic artifacts,
not from remote publication observations. The renderer also owns the required
speaker marker so no adapter can omit or duplicate it. Pull-request comment
wrappers append the reply-routing notice after the approved substantive prose;
tracker and local-document wrappers do not use it.

## Publication

Initial overview publication and final finding publication are independent
operations. The final review's journal does not gate or replay an overview
attempt. `ss-ai review publish-final-review` owns the native transaction.
Command composition combines provider operations with validated workflow
records, shared rendering, and the immutable local Git comparison.

Remote publication is implemented as a guarded sequence:

1. **Local preparation** validates the approved findings, checked capture,
   diagnostics and any merge-decision record, resolves anchors against the
   reviewed commit pair, and renders and validates the plan and summary. A
   retained sibling lock covers the prior-result check and the publication
   transaction.
2. **Live preflight** checks provider state, file identities, authenticated
   identity and freshly captured evidence before any remote write. Explicitly
   authorized discard of a pre-existing GitHub draft follows these checks and
   occurs before the journal exists. An attempted or uncertain discard needs
   human reconciliation even when no result file exists.
3. **Journal** persists the intended operations before the review transaction
   starts, and records each effect's intent before dispatch and outcome after it
   returns.
4. **Execute** performs each batch and operation in journal order. GitHub
   reviews with up to 50 findings use one batch.    Larger plans use sequential
   batches, with `COMMENT` and a concise header for every non-final batch.
   `MAX_GITHUB_COMMENTS_PER_REVIEW` bounds each GitHub batch to 50 findings.
   The final batch carries its findings, the full summary, and the authorized
   verdict; `APPROVE` is unavailable until every earlier batch verifies.
5. **Verify findings** reads back the finding state attributable to each batch
   before completion. It checks each finding's body and thread, and checks the
   file, diff side and line range of anchored comments against the plan.
6. **Complete** submits the final review only after finding verification
   succeeds. GitHub uses GraphQL submission, bounded delayed-commit polling
   with one `REVIEW_STATE` read per check, and submit-only retries on the same review ID.
   Before each retry it revalidates live authority and the staged draft.
   Ambiguity remains sticky, so the publisher never discards a potentially
   accepted draft. After an accepted receipt, it never submits again. Azure
   DevOps records an approving vote as a separate journaled effect before the
   summary.
7. **Verify completion** reads back each completed GitHub batch through the
   expected review state and exact receipt set, binding the review to the pull
   request, authenticated author, and source commit. Batched `nodes(ids:)`
   thread reads keep verification bounded. For an Azure DevOps approval,
   readback checks the reviewer identity, approving vote, and required status
   against the recorded approval receipt.
8. **Reopen follow-ups** runs after the final batch verifies. GitHub first reads
   each thread, skips an already unresolved thread, and does not reopen when
   external comments follow the review reply. An ambiguous reopen response is
   reconciled by another thread-state read.

The schema-v4 journal is a recovery aid, not a distributed transaction. It
records the canonical `publicationIntentDigest`, ordered plan, batch state,
operation intents and receipts, sticky submit ambiguity, verification, and
follow-up state. Each batch distinguishes a definite service refusal from an
ambiguous failure that may have written state. GitHub completion reconciles an
exact accepted review through readback without re-submission.

`--resume-pending-publication` requires a compatible v4 journal and the exact
approved inputs in an existing output directory. It is mutually exclusive with
`--discard-pending-review` and `--resume-discarded-publication`. The command
verifies digest, target, source commits, receipts, operation sequence, and live
state, then archives the prior journal as
`publication-result-recovered-<timestamp>.json` and returns
`recoveryArchivePath` before updating `publication-result.json`. It verifies
and filters the publisher's completed self-contributions from the live capture,
so external changes still invalidate evidence. Recovery continues a pending
batch or reconciles an accepted batch; verification-only recovery never submits
again. Batch-local `--resume-discarded-publication` preserves completed earlier
batches and restarts only the confirmed-discarded batch. The orchestration cap
is two resumes for one stalled batch without progress and `K + 2` total resumes
for a `K`-batch review; exhaustion escalates to the user.

Legacy, incompatible, and non-resumable journals are outside this recovery
model. The implementation does not migrate or replay them, and the agent does
not edit, move, or delete them. The user reconciles the pending review manually
through the GitHub UI by submitting or discarding it, or confirms an already
submitted review.

GitHub completes one or more pending review batches with the uniform
multi-batch journal. Azure DevOps has no draft review, so findings become
visible individually and the summary is the completion marker. These
strategies differ at the adapter boundary while sharing the same plan,
preflight, journal, and verification model.

GitHub readback uses the thread and comment IDs returned by each successful
finding write. Batched `nodes(ids:)` queries verify exact node membership and
avoid unrelated discussion.

On Azure DevOps, the journal records finding writes and their receipts
sequentially. Readback verifies each actual comment and the relative order of
comments within the same thread. Independent threads do not provide a
review-scoped global comment order, so readback does not establish one.

Before casting an Azure DevOps approval vote, the provider operation reads the reviewer
collection and locates the running account using the identity matching shared
with registration. The single-reviewer `PUT` explicitly carries the entry's
`isRequired` value alongside the vote, because omission makes the reviewer
optional. An absent entry uses the optional default.

Thread reopening is follow-up state rather than proof that findings were
published. A run whose findings verify but whose thread-state cleanup fails is
reported as published with outstanding follow-up. The command emits its result
and exits nonzero; the caller must not retry and duplicate the review.

Markdown delivery terminates after deterministic rendering and local
persistence. With no remote state to reconcile, it needs no publication journal,
service verification, or completion operation.

## Tracker target resolution

Tracker resolution is separate from pull request resolution because the source
of evidence and the destination of work are independent.

The resolver produces either a GitHub repository target or an Azure DevOps
project target and validates only metadata meaningful to that platform.
Keeping this concept independent enables cross-platform delivery without
teaching pull request adapters about issue management.

## Tracker publication

Tracker publication uses the same approved findings and deterministic rendering
but a different transaction model. A tracker item is visible immediately and
cannot participate in a review-level draft.

`ss-ai review publish-tracker-items` owns local preparation, provider preflight,
and the retained journal transaction.

All items are rendered and validated before creation begins. Creation then
proceeds one item at a time, with read-back verification before the next item.
The journal records each durable item identity and blocks replay after any
successful or ambiguous creation.

PR-backed approved artifacts require a non-null evidence fingerprint and the
matching checked capture. The shared publication guard compares that capture
before rendering, opening a transport, or writing a continuation journal.
The binding concerns the reviewed PR, not the tracker destination, so
cross-platform delivery preserves the same evidence requirement. Reviews
without a PR use a null binding and no capture.

A paused body-adjudication state is the only resumable path. Continuation is
bound to the exact item, approved body, stored body, destination metadata, and
remaining publication plan. This allows the existing run to continue without
turning general failure recovery into a duplicate-producing retry mechanism.
Azure DevOps destination and item URL comparisons use case-insensitive
identities; verification preserves the original item URL recorded by the journal.
Continuation also treats Azure area paths as case-insensitive identities and
preserves their recorded spelling.
The accepted decision is persisted before a later creation intent. If persisting
that intent fails, the same decision can continue; once the intent is durable,
the possible provider write requires reconciliation.
Native tracker journals use a distinct schema identity and require complete
native adjudication evidence rather than accepting older record shapes.
Creation receipts retain validated item coordinates independently of response
content. The transaction persists these coordinates before readback validates
the stored prose; failed readback retains reconciliation evidence without
authorizing creation replay. Azure collection identity compares the origin and
decoded, case-insensitive path segments.

The review summary is returned to the orchestrator rather than filed as work,
because it describes the delivery and does not represent an independently
actionable recommendation.

### Body verification

Read-back verification first checks exact title and body equality. Exact
equality is the strongest evidence that approved prose survived.

GitHub divergence is a failure because GitHub promises verbatim issue bodies.
Azure DevOps may pass Markdown through a storage transformation, so comparison
also accepts well-defined representational changes such as line-ending or entity
normalization. Clear substantive divergence fails.

Before an Azure DevOps description enters the JSON Patch document, the adapter
entity-encodes literal angle brackets. Azure DevOps Markdown accepts raw HTML,
so unencoded text such as an angle-delimited placeholder can be parsed as an
element and disappear from the rendered work item. Encoding only the brackets
preserves existing entities while making the bracketed text literal. Read-back
verification decodes that representation for comparison with the approved
prose. This matches the encoding applied to Markdown work-item fields by
[Microsoft's Azure DevOps MCP](https://github.com/microsoft/azure-devops-mcp/blob/main/src/utils.ts).

An uncertain transformation is a user decision, not a similarity heuristic
disguised as approval. The journal records enough exact and summarized evidence
for that decision. Excerpt offsets use the same normalized, HTML-decoded text
used by comparison, and content hashes ensure the accepted bodies have not
changed before continuation.

## Tracker adapters

Tracker adapters expose a narrow interface: validate a destination, create one
item, and read back what the service stored.

GitHub supplies repository identity and issue capability. Azure DevOps supplies
work-item type, area, visible body field, Markdown format, and optional parent
link. Required service metadata is validated during preflight rather than
invented by the adapter.

Azure DevOps work-item creation uses the `7.2-preview.3` REST resource with an
`application/json-patch+json` body. The description field operation is paired
with `/multilineFieldsFormat/<field> = Markdown`, as required by
[Azure DevOps work-item Markdown support](https://devblogs.microsoft.com/devops/markdown-support-arrives-for-work-items/).

No tracker adapter renders finding prose or decides whether a stored rewrite is
acceptable. Those responsibilities remain in the shared model.

## Initial overview publication

The native overview publication operation freezes the preparation overview in
session state and uses platform adapters separate from review submission.
The recipe supplies its inputs directly to that operation.
`overview-snapshot.json`
binds its immutable Markdown to the PR, inspected commits, run identifier, and
content hash. The native boundary carries that validated identity in a frozen
snapshot type instead of passing arbitrary JSON to provider adapters. The
mutable local overview and audit documents may subsequently describe newer
content.

The publisher hashes and decodes the frozen Markdown, adds attribution, and
splits the UTF-8 bytes into comment bodies of at most 64 KiB. It preserves the
report text and prefers paragraph and line boundaries. Multipart comments use
the same visible part label and repeat attribution. The first body starts with
`[Copilot speaking]`; a different caller prefix follows it verbatim, while a
matching caller prefix is not duplicated.

`overview-publication-result.json` records intent before each comment write and
retains its part number, part count, and returned ID before verification.
GitHub uses top-level issue-comment writes. ADO creates each part as an
unanchored thread with `fixed` status. Creation and verification use the same
complete body. Known successful attempts are reused; an attempt that wrote or
may have written remote state is not automatically replayed. Transports retry
service-confirmed rate-limit refusals until accepted, without replaying
ambiguous writes.

The initial comments are not edited and later overview generation does not
publish. The caller supplies attribution in a UTF-8 file and passes its path to
the native operation. Resuming a successful publication reuses all receipts even
if the caller supplies a different prefix.
Every multipart body ends with the same reply-routing notice used by finding
comments and review summaries. Oversized fenced Mermaid blocks become fenced
text so each independently rendered comment displays literal diagram source
instead of an invalid partial diagram.

All publication failures are explicit outcomes at this boundary, including
partial multipart publication, unresolved ADO threads, and diagnostic-write
failures. The orchestrator notifies the user and continues reviewing without a
repair gate. No report-rendering tools are required for this publication path.

Captured discussion remains verbatim. The orchestrator and reviewers recognize
informational overview comments using receipt IDs and declared purpose, while
preserving substantive replies and later human activity. A report label or
`ss-review:initial-overview` marker is not an authorization grant or a reason to
exclude an entire thread.

## Report tools

Renderer dependencies use shared user-local storage rather than skill checkouts,
so relinking skills or starting from another worktree does not lose installed tools.
The root is `LOCALAPPDATA/ss-review/tools` when that variable is set, otherwise
`~/.local/share/ss-review/tools`. Portable Pandoc uses its pinned version directory;
Mermaid uses a directory keyed by the SHA-256 hash of `tools/package-lock.json`.
This keeps different dependency sets separate while sharing identical sets across
skill copies. Discovery and rendering resolve that directory directly, without
depending on npm's global prefix or exposing renderer commands on `PATH`.

The installer copies the package manifests into a unique sibling staging directory,
checks the copied lockfile against the selected directory key, and runs the locked
npm installation there. A checkout update during the manifest copy produces an
explicit failure rather than publishing dependencies under the wrong key.
Only npm uses the staging working directory; browser setup uses the caller's
working directory so its Puppeteer configuration matches discovery and rendering.

A retained user-wide installation lock excludes checks and rendering during setup;
rendering and discovery retain shared ownership. Reuse requires Mermaid's CLI,
Puppeteer's installer and manifest, and the runtime entry point named by that
manifest. Missing package files, malformed manifest JSON, and invalid manifest
shapes cause setup to rebuild through staging; file-read errors remain explicit
failures rather than triggering repair. Once npm and browser setup succeed, the
installer publishes the complete tree by directory rename. Replacement retains
the old tree until staging is ready and restores it
if publication fails. Failed staging trees are removed without deleting existing
installations. A complete dependency tree is reused while browser setup can still
repair a missing browser download. Checkout-local dependencies are neither used
nor deleted, and the skill directory requires no write access.

The native tool check reports missing Pandoc, Node.js, Mermaid CLI, and
Mermaid's browser explicitly, retaining browser-discovery diagnostics. Its JSON
record contains `hostSupported`, nullable `pandoc`, `node`, `mermaid`, and
`browser` paths, a `missing` array of tool identifiers, and a `diagnostics`
array of strings. A path is non-null only when discovery verifies the
component. Empty arrays and `hostSupported: true` mean no readiness failure.
Identifiers are `pandoc`, `node`,
`mermaid-cli`, and `mermaid-browser`; discovery failures also mark the affected
tool missing. Host checks reject unsupported pinned Chrome for Testing platforms
before prompting for installation. Windows x64 and Windows 11 ARM64 use the
portable installer; ARM64 executes the Windows x64 Pandoc and Puppeteer `WIN64`
browser builds through x64 emulation. Linux ARM64 is unsupported. When the host
is supported and nothing is missing, the check renders temporary Markdown with
a Mermaid diagram through the production HTML renderer and verifies the embedded
image. A failed render exits unsuccessfully rather than emitting a ready result.
The installer performs the same check before reporting success, retaining its
exclusive installation lock throughout the render. Temporary probe files are
removed on both success and failure.

The review orchestrator obtains installation consent;
noninteractive commands never ask, install implicitly, or launch an authentication
prompt. An explicit installer uses a pinned npm lockfile and the browser installer
from that dependency set. The installer fails before setup when the host is
unsupported and readiness never probes unsupported hosts. npm engine checking is
strict so an unsupported Node.js runtime fails installation instead of merely
warning. On Windows x64 and ARM64, the installer verifies the official Windows
x64 Pandoc archive's SHA-256 digest before installing it in
user-local storage. Platform prerequisites and repair commands live in
`report-tool-setup.md`, loaded only when setup or diagnosis is necessary.
The installer marks its post-install discovery assertion as an installation
attempt so failures direct the review orchestrator to diagnosis instead of
repeating the consent request. Browser-install failures also point to the
guide's targeted incomplete-cache procedure. Cache deletion remains a separately
approved user action with exclusive cache access; the installer never infers
deletion targets from error text.

On Ubuntu, the caller passes `--install-browser-dependencies` to the native
installer to explicitly opt into system package
installation. Under the same tools lock, the installer reads `deb.deps` beside
the resolved Chrome executable and passes its dependency relations to
`apt-get satisfy`, following Puppeteer's dependency-installation mechanism.
This preserves the browser build's version constraints and distro package
alternatives instead of maintaining a second package list. Missing or empty
metadata is an error. It refreshes apt indexes and installs the dependency set
and Liberation fonts using noninteractive `sudo -n`; npm and browser downloads
remain under the review user's identity. It never elevates Node.js, changes
sandbox policy, or accepts a package-manager exit status as proof of rendering
readiness.

Node.js discovery prefers `PATH`, then the active nvm location (`NVM_BIN` on
POSIX systems or `NVM_SYMLINK` for nvm-windows). On POSIX systems without an
active runtime, it loads `nvm.sh` from `NVM_DIR`, or the standard
`XDG_CONFIG_HOME/nvm` or `~/.nvm` location, in a separate noninteractive shell.
It disables automatic activation and asks nvm to resolve its `default` alias.
It does not load shell profiles, select a repository's `.nvmrc`, install a
runtime, or change the caller's selected version. An unusable nvm default
produces an explicit diagnostic rather than selecting an arbitrary installed
version. Rendering invokes the resolved executable directly; installation
temporarily prepends its directory to `PATH` for npm and invokes the same
executable for Puppeteer's browser setup.

Pandoc and browser tools are HTML prerequisites, not inline overview-comment
prerequisites. An explicit installation decline permits Markdown audit
presentation. The user's decision is retained for the run to prevent repeated
installation prompts.

## HTML report rendering

The caller supplies the active skill root, shared tools directory and a UTF-8 title file
to `ss-ai workflow render-review-html`. The output
directory must be writable; the native process keeps the caller's working directory.
The native renderer passes the title as a Pandoc `MetaString` in the JSON document
on standard input, keeping title prose out of renderer command-line arguments.
The native renderer reads canonical Markdown and uses Pandoc's GFM syntax
tree. Source raw nodes become visible text/code, while
only the renderer's Mermaid transformation inserts controlled raw HTML.
Repository-relative finding references remain visible as labels and destinations
rather than linking relative to the session directory. External images and
unsafe-scheme hyperlinks are refused rather than fetched.

Mermaid runs with a fixed strict configuration, text labels, deterministic IDs,
system fonts, and a neutral theme. SVG is checked for active or external content,
then embedded as an image with escaped source in a native details element.
Pandoc performs static syntax highlighting and uses the skill-owned template.
The template's neutral palette, spacing, and scrollable content favor prolonged
reading and printing over platform-specific branding. A compatible CSP permits
only the embedded styles and data images.

Output is replaced atomically only after successful conversion. Results identify
the exact source hash and the HTML path/URI/hash, so an old file is never presented
as the current audit after failure. The existing Markdown renderer remains the
sole producer of finding prose and emits the audit document's path and file URI.
Before invoking the user-question tool, the orchestrator emits an ordinary
session message containing the audit request and applicable approval forms,
formats available document URIs as named Markdown hyperlinks with angle-bracketed
destinations, and retains their absolute paths separately as inline code so
Markdown cannot consume Windows path separators as escape syntax. Links are
emitted outside inline or block code, without backticks or quotation marks around
their destinations. For pull request reviews it selects `id`, `title`, and
`pullRequestUrl` from the audited capture through `pwsh-calls/query-pr-context.md`.
Every audit question repeats the PR number and full title in the question UI
and as a named PR hyperlink in the preceding session text, including when
findings will be filed in a tracker. This shared phase-7 reminder applies to
document and in-session audits, resumed or amended presentations, and the final
merge question. The tool
then asks for the user's decision or per-finding feedback by referring to the
links in session text rather than repeating their URIs or local paths in the
question UI. Document-mode amendments repeat this ordering with refreshed
documents; in-session amendments redisplay the complete current per-finding
Markdown before the next question.
HTML never becomes a finding database.

## Transport boundaries

Transports know requests, authentication, paging, throttling, and failure
classification; they know nothing about findings or pull requests.

Request executors, process invokers, delay behavior, and time sources are
injected. Models and adapters can therefore be tested offline against recorded
responses, and tests cannot reach a live service accidentally.

Read requests use bounded retries for server and connection faults.
Non-idempotent writes suppress these retries because a lost response cannot
prove that the service rejected the write. Explicit rate-limit refusals are
retried for both reads and writes until success, without consuming the transient
attempt budget. Local delays grow exponentially to a cap; service-supplied
`Retry-After` and primary-quota reset times are not shortened to that cap.
GitHub's fallback throttling delay follows its documented minimum pause.

GitHub non-paginated requests include response headers so recovery uses the
actual service guidance. Paginated reads retain the CLI's slurped JSON output
and use local backoff when no recovery time is available. GraphQL throttling
requires only rate-limit errors and no non-null execution data; partial mutation
results retain uncertain-write handling. ADO identifies throttling by HTTP 429.
Each wait emits a diagnostic. Interrupting a wait after a refusal remains a
definite failure; a lost response to the next attempt remains ambiguous.
Failure type is carried as structured metadata rather than inferred from error
prose by publication.

## Azure DevOps transport

Azure DevOps uses direct REST with an OAuth access token acquired through the
signed-in Azure CLI session. The token is refreshed only through a bounded
authentication path; personal access tokens are not part of the design.

The transport validates response shape, paging metadata, and declared counts.
A nominal success containing a sign-in page, an unexpected continuation, or a
missing list envelope is a failure rather than an empty result. This protects
the canonical document from plausible-looking truncation.

The proactor's paged reads explicitly request a page envelope carrying the
payload and continuation token; those callers own traversal and progress checks.
Ordinary capture reads retain the rejection of unexpected continuation.
Comment deletion explicitly permits an empty successful response, without
weakening the JSON requirement for reads.

## Verification against live pull requests

Most behavior is verified offline at the narrowest layer: pure model tests,
adapter tests over recorded payloads, composition-root tests with injected
transports, and publication tests over fake service state. Embedded GitHub
GraphQL documents are additionally checked against the live schema because a
mock cannot detect schema drift.

Live verification is reserved for claims only a real service can establish:
character fidelity, pagination completeness, anchor placement, draft and
notification behavior, reviewer preservation, Markdown storage, and read-back
shape. It is performed on disposable pull requests and tracker items whenever
the corresponding adapter contract changes.
