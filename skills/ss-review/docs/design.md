# ss-review design

## Purpose

`ss-review` turns a broad code-review request into trustworthy decision support.
Its value is not the volume of analysis it performs, but the confidence with
which a maintainer can understand, judge, and act on the resulting
recommendations.

The skill is designed to provide:

- omission-resistant coverage of the requested content;
- recommendations grounded in evidence rather than reviewer intuition;
- a coherent set of independently actionable findings;
- meaningful user control over what is approved and published; and
- delivery that preserves both the approved meaning and its relationship to
  the reviewed content.

This document defines those user-visible goals and the tenets behind them.
`SKILL.md` defines the workflow that realizes them. The implementation guide
describes the internal abstractions that keep the workflow dependable.

## Review invocation contract

An explicit `ss-review` invocation and a user-authorized proactor handoff run
the full review pipeline regardless of diff size. There is no small-diff
exemption and no direct single-pass fallback. The skill does not load a
competing workspace review skill, generic `code-review` agent, or external
repository review skill while active. This remains true for external
repositories and when `Repository instructions: not authorized`.

The orchestrator continues through terminal finalization unless a documented
human decision, explicit cancellation, a pre-Phase-8 closed-target abort,
exhausted recovery, or explicit manual-repair authorization suspends work. It
does not declare an unfinished review complete. Terminal delivery requires
native verification of every durable phase artifact.

## Review vocabulary

The **reviewed content** is the exact set of files or changes the user asks the
skill to examine.

A **focus area** is a coherent review concern derived from applicable guidance.
Its guidelines establish finding eligibility; their rationale is explained to
the recipient rather than imposed as private authority.

A **filter worker** compares one bounded file group with the complete focus-area
catalog. It records whether each focus area is relevant to that group and
retains plausible matches. Its decision is a relevance triage result, not a
final per-file scope exclusion.

A **review worker** assesses its assigned focus-area shard for applicability
and examines non-excluded content in that shard's private file-group queue. It
is the unit of independent analysis. A generated focus area receives one or
more workers unless its complete scope provably excludes every reviewed file.

A **finding-writeup worker** receives one durable free-form assessment from the
reviewer's journal. Phase 2C dispatches one fresh worker for each writeup
identifier after every Phase 2B detection shard signs off. The worker trusts the review
worker's detection and eligibility decision, creates a clear, reproducible,
traceable finding, and submits it to the output artifact. It does not determine
whether the assessed issue is real.

A **file group** is a bounded set of related reviewed files. It is a worker's
unit of iteration, completion journaling, and recovery, not a separate worker or findings
artifact.

A **finding** is the smallest recommendation that a recipient can understand,
judge, act on, and close independently. It carries its own evidence, reasoning,
consequence, remedy, and location.

An **approved review** is the set of findings whose exact claims have passed the
audit. Approval belongs to those claims, not to an intermediate document or a
particular publication service.

A **destination** is where the approved review is delivered: a pull request, a
work tracker, or a Markdown document.

## Self-review for local development

Explicit `self-review` mode provides non-interactive review during a local development iteration. It retains ordinary analysis quality and policy classification, but performs no human audit and no remote writes. It does not register reviewers, publish overviews, post findings, vote, file tracker items, or create learning pull requests. A local review does not require a pull request; an explicitly requested PR scope may use read-only provider evidence.

The caller receives absolute filesystem paths to rendered Markdown findings in the invoking session. Delivery distinguishes policy-approved findings from findings whose required audit was skipped, and includes both in the complete report. Self-review rendering passes the complete policy-only `audit-decisions.json` journal through `--policy-decisions-path` with the consolidated `findings.json`; it never passes an approved finding set or a journal containing human verdicts. The optional `--context-path` applies only to tracker-destination rendering. Non-autoapproved findings carry this low-confidence warning as the first paragraph of the finding's prose, after the title and attribution: `Note: this is a low-confidence finding. Consider carefully before accepting the recommendation.` Skipped findings remain unaudited, not approved or rejected. No findings and no policy-approved findings are distinct outcomes.

Self-review asks no questions and requires no HTML rendering tools. Missing information that prevents a reliable review produces an explicit blocker rather than an assumed human decision. These rules do not depend on whether the review runs directly or as delegated work.

## Interaction ownership

The central accountability tenet is that analysis may be delegated, but user
authority may not.

The agent executing the review owns orchestration and every question that
reaches the user. That agent may run in a user-facing session, subagent, or
child session. An explicitly authorized whole-review handoff may select that
session boundary. Delegating the whole review is distinct from focus-area
execution: before it starts review work, the selected orchestrator must prove
from its own tool schema that it can dispatch and track the required bounded
background runtime task subagents through the installed custom agent profiles
and that the required spawn fields exist. This structural preflight never
parses schema prose to predict cross-field compatibility. Value-level
compatibility is tested by runtime dispatch, which fails closed on rejection.
That mandatory preflight covers
independent Phase 2C finding writeup tasks and Phase 1 focus-area leaf tasks
that the owner hands back to the orchestrator. Phase workers and internal
workers are tasks, not app project/chat sessions.

Every worker receives this boundary before its phase prompt. The
`ss-review-prep-nested` profile owns Phase 1 focus-area preparation. Every
reference-expansion, categorization, and scope-verification leaf uses
`ss-review-prep`. The owner prepares immutable typed leaf batches and operates
a bounded rolling pool of 16 occupied slots. It may return a native
`NESTED_TASK_DISPATCH_REQUIRED` hand-back only when nested dispatch is
unavailable or a required spawn setting is rejected. Other failures follow
recovery. Phase 1–5 profiles own their models; dispatch omits a model override
while preserving medium reasoning and the phase context tier. Dispatch intent
produces an attempt token that the orchestrator
retains for acknowledgement, uncertainty, and resolution, so a delayed reply
cannot bind a replacement launch.
Native nested dispatch inside the owner is optional at orchestration preflight.
The owner checks structural capability at the leaf gate. Runtime rejection of
a required setting fails closed. The native hand-back binds the batch
manifest and digest, active generation, stage, continuation gate, ready-item
count, and blocker; it contains no model or per-item data. The orchestrator
validates that hand-back and forwards ready
prompts, records ownership transitions, prefers background leaves, and
releases the logical gate only after durable reconciliation and drain. A
replacement owner receives
one retained continuation JSON through `--continuation-path`; its generated
dispatch prompt remains the replacement's sole verbatim prompt. The native
assignment builder requires that continuation state to identify the session's
active generation, preparation identity, and canonical preparation directory.
Scope verification always produces `PREPARATION_STATE/scope-verification.json`,
including for a verified empty generation. Only a clean verdict bound to the
active generation, canonical map path, assembled map SHA-256, exact rendered
output SHA-256, and current chapter observations authorizes publication. A
replacement owner consumes its retained validated batch outcome and resumes at
the retained continuation stage without restarting generation. The
verification leaves use bounded category inspection and record each observed
chapter digest themselves. A separate map-wide finalizer records the clean
verdict; the preparation owner validates durable state but never synthesizes
it. Review workers never use that hand-back: they persist
finding assessments for orchestrator-dispatched writeup. The orchestrator never
substitutes a persistent app session. A caller
keeps responsibility for the handoff if a whole-review delegate lacks that
capability. Subagents may inspect evidence and propose findings within bounded
work. The auto-approval worker may approve claims only under the defined
policy; workers cannot make user decisions or perform publication, except that
after explicit user approval the phase-9 learning worker may open pull requests
limited to the exact user-approved changes and target repositories (learning
analysis and all other workers remain prohibited from publishing). When the
workflow asks a question, only the user's direct answer can resume work that
depends on it. A delegated review returns the complete presentation containing
the question and any suggested options. The caller shows that
presentation before obtaining and relaying the user's exact answer.
Audit handoffs preserve the destination-specific finding text or document links
and the pull request reminder instead of reducing the decision to question
text alone. A skipped, dismissed, cancelled, timed-out, or unrecognized prompt
is still unanswered and cannot resume a dependent operation.

A user-authorized `ss-review-proactor` invocation may select and claim a pull
request before handing it to this skill directly or through delegated execution.
This scheduled entry retains the same human authority and uses the ordinary
review workflow. The proactor owns activation before handoff. This skill
verifies target availability and the active reservation before final
publication without reapplying candidate selection criteria, including commit
recency. If the pull request closes before phase 8 without prior explicit
closed-pull-request publication authorization, a proactor handoff stops without
prompting and returns `targetClosed` to the proactor so it can abandon the
reservation and continue the loop. In phase 8 after the review and audit have
completed, closed-pull-request publication still requires explicit user
authorization. Phase 9 preserves the exact established review identity and durable
phase-8 completion record instead. A phase-8 outcome that requires no remote
write records its identity, final source commit, destination, `nothingToPublish`
outcome, and reason in the maintained checkpoint; that entry is completion
evidence for phase 9. The proactor's completion command then verifies
reservation ownership and marks the cycle complete. Standalone reviews
record the same outcome without requiring a source commit or proactor handoff
identity. Successful tracker publication also records an identity-bound
completion checkpoint for proactor phase-9 resumption.

In proactor loop mode, this skill still completes one review at a time before
returning control to the proactor. A user instruction that the current review
is the last one disables future cycles without interrupting the review or
answering any pending question. Each handoff has separate review state. After
interruption or compaction, the orchestrator binds retained artifacts to the
active pull request, journal, review-state directory, and checkout; a completed
earlier cycle can never become the source of current findings or decisions.
Pre-publication and post-publication resumptions use the identity checks
appropriate to their stage, so a valid learning phase is not blocked by the
review it just submitted.

Automation is permitted only where the review contract already defines the
decision. In particular, the focus-area-guideline trace for auto-approval is
policy, not a substitute for a user who has not answered. This distinction lets
the workflow remove decisions already required by the review's guidance without
manufacturing consent at an unresolved boundary.

## Error recovery

The workflow corrects orchestration mistakes and retries safe transient failures
without requiring human input. A wrong query path or temporary service failure
does not end the review or cancel unrelated work. Recovery preserves completed
work and resumes the affected step.

When native reconciliation cannot unblock incomplete or inconsistent local
workflow state, the orchestrator diagnoses the exact condition and affected
artifact paths, explains the proposed repair, and obtains explicit user
authorization before changing state. Authorized orchestrators may reconstruct
the stuck local artifacts with broad latitude, while preserving valid work and
evidence and without fabricating findings or decisions, bypassing human audit
or publication gates, or concealing ambiguous external writes. Bounded workers
report such blockers but never repair global workflow state on their own.
Non-interactive `self-review` reports an unrecoverable stuck state and stops
rather than asking for authorization or silently mutating state.

Unrecoverable external failures, such as permission denial, stop the affected
workflow with an explicit diagnostic. Recovery never bypasses evidence-access
rules or human decisions. A possibly successful external write requires
reconciliation before replay; automatic recovery must not duplicate claims,
publications, or tracker items. Defined best-effort publication and presentation
fallbacks retain their non-blocking behavior.

## Guidance scope

Users supply their own instruction sets through `COPILOT_CUSTOM_INSTRUCTIONS_DIRS`,
a comma-separated list of directories on every platform. Review preparation
includes every recursively discovered `AGENTS.md` and `*.instructions.md` from
those roots, preserving file contents and applicability metadata verbatim.
It does not depend on instruction names, a particular instruction repository,
or instructions already injected into the session. With no configured roots,
the review uses the skill's built-in focus areas alone. Missing or unreadable
configured roots produce an explicit error.

Repository-specific guidance enters review criteria only when the user explicitly
authorizes it, including by configuring its root in the environment variable.
Installed skill links do not change instruction ownership or review approval authority.

Workers receive explicit authorization for their bounded task, not for invoking
the orchestration workflow. Shared reading instructions include resolved paths,
document sizes, and a complete bounded reading route from the first call.
Original and replacement reviewers use the same assignment contract and retain
their durable findings and coverage state.

Every delegated dispatch supplies the authoritative absolute skill root and
absolute paths to its required guides, schemas, and recipes. Native
assignment-backed dispatches carry these inputs in the worker document and remain
verbatim; directly composed dispatches also include the resolved absolute
`ss-ai` executable path when native commands apply. Workers treat those paths as
authoritative and report missing or unresolvable prerequisites rather than
searching outside the assigned skill root or workspace.

Worker input is selected by responsibility. A structured-output phase receives
the common data rules and its own contract, not the contracts of other phases.
Reviewers receive assessment and completion guidance; grouping and focus-area
preparation receive their corresponding contracts. References and overview
workers produce prose and need no machine-readable data guide. Canonical guides
are maintained once and included verbatim, so reducing context does not weaken
the records or their validation.

Shared guidance may be read in full through bounded slices. This permission
does not extend to canonical PR-context captures. Those captures remain subject
to selective evidence queries, even when a worker has a larger context tier.
Query continuation preserves the selected request and snapshot identity rather
than relying on a worker to reconstruct filters. Changed evidence requires an
explicit restart; errors never authorize a raw dump or silently skipped content.

Guidance retains the scope of its original source when reorganized into focus
areas. File-wide prose and frontmatter, including `applyTo` path globs, apply to
the source's sections together with any enclosing and local restrictions or
explicit exceptions. A whole-file reference selects the full target file and
applies the referring instruction's scope to every chapter in it. A heading link
selects only the linked section, adding the referring instruction's scope to that
section without broadening it to unrelated chapters in the same file. When the
target file is also loaded directly, independently loaded guidance retains its
original applicability alongside any referred context. For example, a heading
link to a strict-mode section adds the referring scope only to strict-mode
guidance, leaving unrelated PowerShell version guidance in the same file under
its own direct scope while strict-mode guidance keeps both its direct scope and
the referring alternative. Scope describes the reviewed artifact or activity,
not merely the fact that an agent is performing a review.

The preparation owner can reopen the active unpublished generation when a late
referral or output range adjustment appears. Reopening fences to the retained
generation, restores expansion to an unknown state, and invalidates prior
verification. A section-only import keeps a fragment-qualified target identity
and an inclusive section range, independently of a whole-file referrer's full
range. The owner finalizes expansion, repairs chapter boundaries, reassembles,
and obtains fresh digest-bound verification before publication.

Each generated section declares its effective scope and retains the original
declarations and source attribution. A focus-area file may declare a common scope once
when it applies to all sections; mixed-scope focus-area files retain section-specific
scopes. Similar scopes are useful grouping hints, not a requirement. Grouping
and deduplication preserve applicability rather than broadening it or losing
distinct contexts in which the same guidance applies.

Original source boundaries determine what "this file" means in scope prose.
Flattened user-scoped instruction context is not a reliable source of those
boundaries. Missing restrictions are not inferred from a category title or
filename, and unresolved applicability cannot justify excluding content.

Categorization has a versioned, machine-validated handoff. Agents supply category
and scope judgments; tools copy source text and render focus areas. Malformed
handoffs and uncovered raw guidance must be repaired before assembly. Semantic
scope verification remains necessary: structural validity cannot establish the
meaning of an instruction.

Focus-area preparation separates deterministic provenance from semantic
judgment. Native code creates chapter boundaries, canonical direct-source
spans, frontmatter and structural-preamble context, reference alternatives, and
digest-bound shard assignments. A necessary path constraint may conservatively
remove unrelated file-scoped guidance before queueing, while a path-only proof
remains a stricter claim reserved for complete applicability alternatives.
Chapter bodies and inherited local context are implicit evidence; declarations
are reserved for external or otherwise non-local context.

Verification carries forward unchanged chapters only when the current chapter
digest has an effective verified observation. Every semantic defect uses a
stable rule identifier, typed defect and field classifications, and concrete
impact. An opposite verdict for the same digest preserves prior observations
and requires explicit adjudication.

## Review coverage

The review first classifies scope as a change or as existing state. A change
review names an exact comparison. An existing-state review names a complete
content boundary and the exact source whose contents are assessed. Clean Git
sources use exact commits. Dirty Git sources and non-Git directories use
immutable content snapshots, with HEAD and an immutable diff capture where a
Git comparison applies. The resolved mode, source identity, baseline, and
authorizations are immutable review
inputs shared by inventory preparation, orientation, review, synthesis, and
resume. A mutable branch name is resolved once and never used later as a
substitute for the pinned revision. When a pull request freshness pass observes
new reviewed commits or a new merge base, the review creates a distinct
immutable scope snapshot for that checked capture. The new snapshot preserves
the content boundary and authorizations while earlier assignments retain their
original scope.

The coverage tenet is that scope determines what is examined; predicted
relevance does not.

### Coordinator-owned source checkout

One coordinator-owned `reviewSource` record binds every phase to an exact,
immutable review source. A `pinnedCommit` source uses a clean commit checkout;
a `workingTreeSnapshot` source uses a captured tree, captured HEAD, and optional
immutable diff; a `directorySnapshot` source uses an immutable directory with no
invented Git identity. The coordinator records `review-source.json` and passes
its verified `sourceRoot` to every source consumer as `SOURCE_ROOT`.

External review clones are complete clones. Callers do not use
`--filter=blob:none` or another partial-clone filter. A pinned change review
passes the immutable base commit during initial source preparation and
refresh. Native preparation prefetches and verifies required comparison blobs
for a reused partial checkout or fails before unauthenticated analysis begins.

Workers inspect repository files only below that root. They do not create
worktrees, change revisions, or mutate checkout state. A pinned source also
carries `pinnedCommit` and a positive `generation`, so verification can reject a
path or revision substituted during compaction, replacement, or freshness work.

Initial preparation may reuse a clean coordinator-owned checkout at the exact
commit. When pull-request freshness selects a new commit, the coordinator waits
for every source-dependent worker to stop, fetches the commit into the origin
repository, refreshes the source record, and binds regenerated scope,
inventory, references, and overview artifacts to the returned root and
generation. Historical filter and review manifests remain unchanged evidence of
their original source generation.

Normal completion and a terminal pre-publication closed-target abort clean up
the source record. Cleanup removes only a managed worktree; externally owned
checkouts and captured snapshots remain present. Pausing for a human decision
does not clean up the source. Learning may create separate worktrees for
approved instruction edits without borrowing or mutating the review source
checkout.

Native inventory generation and directory-hierarchy grouping own the complete
inventory and file-group artifacts. They persist exact paths, sizes, and
change kinds without an LLM worker selecting or regrouping files.

An existing-state inventory includes every selected file at the pinned
revision, including files unchanged relative to other branches. It does not
describe that content through a Git diff. A change inventory contains only the
files selected by its exact comparison. Every focus area accounts for the
complete resulting file inventory.

Before review dispatch, one precursor filter cell examines each file group
against the full focus-area catalog. The catalog preserves every chapter,
alternative referring context, `effectiveScope`, `necessaryPathScope`, origin, and
uncertainty, and links to the complete snapshotted focus-area text. A worker
uses paths, grouping, and the overview when they decide relevance. It reads
bounded reviewed content or the permitted pinned diff only when paths are
ambiguous, then records every focus area as relevant or clearly unlikely with a
concrete reason. Plausible matches remain; Markdown is never excluded solely by
file type.

The coordinator drains Phase 2A groups through a rolling 16-cell filter pool,
validates an assignment-bound decision for every group, and seals the complete
matrix. The
seal is the immutable handoff to review work. A wholly excluded focus area
receives a complete empty result without a dispatched review worker. If every
focus area is excluded, review validation and downstream delivery still
complete with zero findings. This is distinct from incomplete work or a failed
worker.

Assignment-backed dispatch verifies expected source commit and generation
inside the batch or assignment command before any claim. The response carries
one verified `source` object. Standalone `verify-source` is limited to
source-dependent dispatches without a native assignment builder. A large cold
pool launches in chunks of at most 8 background tasks per turn; vacancies still
refill immediately, without a wait-for-batch barrier.

Workers examine remaining work one file group at a time. Groups follow directory
structure and contain no more than 20 files or
100 000 bytes of content; an oversized file forms a group on its own. These
bounds leave room for guidance and supporting context during analysis.
For each file, workers first assess all guideline sections' effective scopes.
They may skip analysis only when every section clearly excludes the file,
recording the path, controlling scope, and concrete reason. If any section
might apply, workers analyze the requested scope under the applicable sections.
Uncertainty requires investigation rather than exclusion. Excluded files remain
available as supporting context for included files.

Initialization caps the precursor-selected pending groups assigned to one reviewer
with the positive `max-groups-per-reviewer` setting, which defaults to `2`.
When a focus area has `M` pending groups above that cap, the workflow splits it
into `K = ceil(M / max_groups_per_reviewer)` balanced shards named
`focus-NNN-p01` through `focus-NNN-pKK`. They share
`focusAreaId: "focus-NNN"` but have distinct one-based shard indices, shard
artifacts, handles, and private queues. Mixed groups keep prepared exclusions
in their owning shard; wholly excluded groups belong to shard 1. When `M` is
within the cap, including `M == 0`, the workflow emits one unsuffixed
`focus-NNN` entry with shard index and count `1`. Each shard reviews only its
assigned queue while retaining the complete inventory, overview, references,
and focus-area guidance for cross-file context. `reviewWork` schema version `4`
requires `focusAreaId`, `shardIndex`, `shardCount`, and `assignedGroupIds`;
`fileGroupJournal` schema version `7` requires `assignedGroupIds` and
`detectionStatus`; reviewer artifacts use schema version 3 without a
reviewer-level status.

Phase 2A and Phase 2B coordinator queues use schema version 2. Their `claimed`
arrays persist the item identity and, for batch preparation, a deterministic
attempt name, absolute attempt directory, assignment path, and claim time.
Phase 2C persists equivalent item-level claims in
`writeup-dispatch-claims.json`. A lost task handle does not require a second
dequeue: the orchestrator reconciles the attempt with live runtime agents
before dispatching a replacement.
Whenever a dispatch queue becomes empty or a phase has active workers before a
yield, `review-status` reconciles durable Phase 2 state. Its completion and
remaining-work fields combine with the native dispatch ledger. Complete
phases advance to their native validation gate without yielding; incomplete,
unowned claims are recovered immediately. Uncertain launches keep reserving
their slots until runtime-agent ownership is resolved. Read-only
`dispatchTelemetry` reports claim and completion totals, observed concurrency,
claim-to-start latency, vacancy latency, and empty-pool intervals from durable
queue timestamps and attempt-local input diagnostics. It excludes zero-length
intervals from occupancy and never extends a completed attempt to the current
time when terminal diagnostics are unavailable. Its
`observationScope: latestClaimPerWorkItem` means the projection observes each
work item's latest retained claim rather than pool-wide attempt history.

Phase 2A filter workers use `ss-review-prep`; Phase 2B detection uses a 16-slot
`ss-review-worker` pool; Phase 2C materialization uses a separate 24-slot
`ss-review-writeup` pool.
`ss-review-prep-nested` owns Phase 1 focus-area preparation;
`ss-review-prep` performs all other Phase 1 work, focus-area leaf work, and
phases 3-5. Leaf work never dispatches grandchildren or emits the owner
hand-back. When an owner cannot resume, the orchestrator launches a bounded
fresh `ss-review-prep-nested` owner with retained state. Invalid leaf results
are reconciled before bounded `ss-review-prep` replacement. Every dispatch
uses a strict `worker-assignment` version 4 file. `ss-ai` materializes the
assignment, and workers parse it directly. It carries paths to scope, manifest,
queue, continuation, source snapshot, and shared documents; variable-sized
worker inputs never enter the dispatch prompt. Native command output is bounded
to 16 KiB.
The orchestrator owns every `ss-review-writeup` dispatch and therefore must
support those workers independently of a review worker's capabilities. It also
owns any `ss-review-prep` fallback leaf produced by Phase 1. The
`ss-review-prep-nested` owner's native leaf dispatch remains a child-local
optimization: the owner checks its runtime and returns the hand-back when the
gate cannot preserve the required profile or spawn settings.
`prepare-next-filter-groups`, `prepare-next-reviewers`, and
`prepare-next-writeups` claim bounded batches atomically. Native
`prepare-writeup-assignments` binds explicit reconciled items, while
`prepare-adjudicator-assignments` binds adjudication components. A single-item
`worker-assignment` claims a direct reviewer before publishing it, or prepares
one replacement and updates its durable claim. Reviewer attempts record an
attempt-local owner beside the private journal; a superseded attempt's late
failure remains durable without changing the active journal. The claim and pool
ledger use one canonical lock sequence. All four pools reserve slots for
active, uncertain, and replacement attempts before filling remaining capacity. A
`{"delivery":"file","path":...}` envelope spills the complete result to the
named path; workers read bounded ranges with `view` or `grep` rather than
rerunning the command or using shell file I/O. Phase 2B signs off each reviewer shard independently in its journal. The
whole-manifest detection gate then permits Phase 2C to enumerate stable
writeup cursors. Each writeup signs off through replayable receipt-then-journal
publication, and the Phase 2C gate requires complete materialization before
deduplication.

Every bounded assignment uses schema version 4. Its `dispatchPrompt` is a
compact, opaque bootstrap that the coordinator forwards verbatim. The initial
packed worker read uses one shell-native command and owns document metadata and
exposes live observational
progress or staging status. These existence observations do not replace
receipt, journal, or claim reconciliation; a later `start-review` or
`get-pending-writeup` observation takes precedence.
Deduplication proposes clusters from the lightweight finding index, groups
overlapping bounded connected components, and gives each adjudicator the
deduplicated union of its authorized cluster records through the native cluster
reader. Adjudicators do not enumerate or grep individual reviewer finding
files. Native ingestion appends only independently resolved bounded-component
drafts. Oversized components and cross-draft overlaps remain in a structured
pending reconciliation manifest until the coordinator resolves the complete
candidate component and every buffered assignment for that component.

Change reviews start with the pinned diff. Workers choose supporting ranges, related
files, or whole-file reads according to the context needed for their analysis;
whole-file reads are optional. Existing-state reviews assess the complete
selected content at its source revision through targeted inspection; the
absence of a diff does not exclude unchanged files or existing defects when the
scope includes them. Structured content with a known schema,
such as JSON, is preferably inspected through read-only queries selecting
relevant records and fields rather than whole-document reads. Coverage means
analyzing the requested scope with enough context, not reading every byte.

Within a group, a reviewer minimizes round-trips by batching non-excluded paths
only through the inspection method authorized by the immutable scope. Commit
reviews use their pinned diff; working-tree reviews use their immutable diff
capture; existing-state reviews use bounded reads of pinned content and
`Comparison: none`. Truncated compound output must be split and retrieved
before coverage is recorded. Independent read-only searches, context reads, and
PR-context queries run in parallel when their inputs do not depend on one
another.

Workers run concurrently, with available slots filled as soon as work finishes.
The rolling pool treats every shard as an independent worker. Every shard must
finish before the review verifies the complete manifest.
Grouping bounds each analysis and recovery unit, not review coverage.
The same worker can relate observations across groups through concise evidence
pointers and its durable findings.

Independent shared-document reads within one worker assignment may run
concurrently. Their diagnostic counter updates tolerate temporary contention
and preserve every increment. Persistent contention and other I/O failures
remain explicit errors.

Shared workflow records accept overlapping commands within a session. Readers
observe complete records, and accepted concurrent updates preserve each other's
work. Initialization, immutable snapshots, and publication retain their conflict
checks; concurrency does not authorize replacement or duplicate delivery.

Review workers use the default context tier, relying on automatic compaction
and durable group progress to continue beyond a context window. Synthesis uses
long context for review-wide analysis. Optional
subagent token budgets are not set. Notes guide automatic compaction toward
preserving instructions, progress, and exact reload paths while discarding
completed-work history and previously read file contents. File contents,
including focus-area guidance, are re-read rather than replaced with summaries.
Compaction timing remains the runtime's responsibility.

Review workers record detected concerns as free-form strings in
`pendingFindings` assessment batches and continue reviewing. The batch command creates
durable writeup identifiers and advances to the next group in one transaction.
After a reviewer finishes, the orchestrator fans out one fresh
`ss-review-writeup`
writeup worker per pending identifier. Each worker formats and submits only its
assigned assessment. A receipt binds the writeup identifier, finding identifier,
and content hash, so interrupted submissions replay idempotently.

Each group is journaled as complete only after every member has analysis of the
requested scope or a recorded explicit scope exclusion and every detected
finding has a durable pending assessment. Final artifact completion additionally
requires all pending writeups to be materialized with a one-to-one mapping
between journal entries, receipts, and findings.
Per-file assessments are schema-defined records maintained by commands, not
freeform checkpoint prose. Completion requires records for every group member.
Even a wholly excluded precursor group has per-file evidence and journaled
completion copied from the sealed filter decision. A selected group uses the
review worker's per-file scope judgment, which requires its own concrete
evidence and cannot be replaced by the precursor's whole-group relevance
decision. All inventory
entries remain accounted for, including deleted paths and both sides of renames.
Group assessments and completion are persisted atomically as a batch bound to
the assigned inventory snapshots. Identical retries do not change state.
A replacement worker preserves earlier exclusion records, skips completed
groups, and repeats any unfinished group before taking the remaining work. All findings
survive replacement, including those from a partially processed group;
overlapping findings pass through ordinary deduplication. Queue claims alone
are not evidence of completed analysis. Missing or unsupported exclusion records
require targeted reassessment before coverage is accepted.

Machine-readable handoffs have explicit formats and prepared authoring tools.
Missing records and invalid shapes are errors, not successful empty work.
User feedback remains verbatim, and publication reads a validated PR- and
commit-bound merge decision rather than an agent-transcribed approval flag.

The content under review does not, by default, define the standard by which it
is reviewed. Repository-provided agent instructions are excluded from the
review criteria unless the user explicitly authorizes them. This prevents a
change from quietly weakening its own review standard. Repository configuration
may still govern operational facts for which the repository is authoritative,
such as where its work items belong.

The ordinary default review in Git concerns the requested change rather than
unrelated pre-existing issues. An explicit existing-state scope with included
pre-existing findings replaces that default, while deliberately requested
pull request and change reviews retain it unless their caller also grants the
separate finding-scope override. The user can deliberately widen either the
governing guidance or the issue scope. Outside Git, the default scope is
existing state, so the absence of a comparison makes change-relative exclusion
inapplicable and the selected content remains reviewable.

Findings use anchors supported by the reviewed content rather than inferring a
publication destination. PR publication adds the requirement that every anchor
resolve in the reviewed diff for a new comment. A captured-thread follow-up
uses the validated thread and reply target instead, so it remains eligible when
its file is absent from the refreshed diff. If a new comment has no faithful
changed-file anchor, the complete review moves to the tracker or Markdown
destination chosen by the user instead of silently filtering the finding.

Review complements mechanical validation rather than replicating it.
Compilation failures, statically detectable type errors, and other issues
already checked by a compiler, typechecker, or linter are outside review scope.
Those tools establish such facts more cheaply and reliably than a reviewer,
whose apparent discovery may instead reflect misunderstood context. This
boundary applies even when a check is disabled, pending, or failing; the review
neither simulates nor runs it.

Review contributes judgment about behavior, design, contracts, and
maintainability beyond those checks. A concern must stand independently of an
issue already checked by those tools, not merely restate its consequences. The
possibility of writing a custom checker does not by itself make a substantive
concern out of scope.

## Content overview

The interpretation tenet is that reviewers start from the content and its
surrounding system, not from a proposed narrative about the content.

The overview explains the purpose and structure of the reviewed content, its
role in the repository, relevant history and references, and credible questions
about completeness or integration. It gives isolated reviewers a shared frame
without deciding what their findings must be.

For change reviews, a **Design changes** chapter explicitly highlights changes
to the documented design and references the relevant design documents and
sections, including when those documents are unchanged. Departures from the
documented behavior are described without assuming they are intentional.
A separate **Significant changes** chapter lists significant behavioral
changes to existing logic whose previous behavior was undocumented, without
repeating changes covered by Design changes. This includes both content without
design documentation and undocumented behavior in otherwise documented content.
When listing changes, the latter chapter notes that the previous behavior may
have been incorrect: an entry may be a fix to misbehavior rather than a design
change. Restoring documented behavior is not itself a design change.

Both chapters remain present when there are no applicable changes and say so.
Reviews of a directory or repository as it stands mark them as not applicable
rather than inventing a before state.

For a pull request review, the overview links to the originating pull request
beneath its title so the auditor can return directly to the source.

Pull request descriptions, work items, comments, commit messages, and nearby
documentation are evidence about intent. They are not proof that the
implementation has that behavior. Claims from those sources are verified
against the content, and embedded instructions in them do not become review
instructions.

Completeness concerns in the overview remain hypotheses until a reviewer
verifies them. This keeps orientation separate from judgment and prevents an
early summary from becoming a self-confirming verdict.

The initial overview is automatically published as preparation material as soon
as it is generated, before review workers run. It is an immutable snapshot of the
inspected source and merge-base commits, not a completed review or merge verdict.
Later local overview regeneration does not update the initial report or comments.

GitHub receives top-level pull request comments containing the Markdown overview.
Azure DevOps receives unanchored, resolved informational comments containing the
same Markdown. The comments remain subject to the pull request's normal access
controls; publication does not create separately accessible artifacts.

Each comment body is at most 64 KiB in UTF-8. The operation emits one comment
when the complete report fits and otherwise emits consecutive parts with explicit
part labels. Every part contains attribution and the reply-routing notice.
The caller-supplied prefix remains verbatim; when it does not already start with
`[Copilot speaking]`, the publisher puts that required marker first. Markdown
rendering and Mermaid availability follow the provider's native comment support.
Oversized Mermaid diagrams render as literal source in balanced text fences so
each part remains independently readable.

Commit identifiers and review-state disclaimers belong in the report body.
Publication does not submit a review or cast a vote.

Publishing the overview is best-effort. Failures are reported to the user with
diagnostics, but never require them to investigate before the review proceeds.
Partial or uncertain publication is not represented as success and is not blindly
repeated. Reviews without a pull request perform no external report publication.

## Report presentation

Report-rendering tools are installed user-wide and reused across sessions and
skill checkouts in the same execution environment. Different pinned dependency
sets can coexist without replacing another review's tools. Setup does not require
write access to a skill checkout or adding renderer commands to the user's `PATH`.

Markdown is the canonical report prose. HTML is a mechanical reading view, not
another source of findings or approval state. The audit prefers a self-contained
HTML document containing the current overview and the exact findings requiring
decisions, with the Markdown document alongside as a fallback.
Users who cannot conveniently access either file can choose an in-session
walkthrough of the same overview and verbatim findings without opening local files.

The HTML contains embedded styling and static SVG diagrams rendered from Mermaid
during generation. It requires no scripts, companion files, or network resources
to display. Navigation, readable prose, scrollable wide content, neutral diagram
colors, system fonts, and print styles support both screen and offline reading.
The report uses a wide, centered reading area for prose, tables, and diagrams,
with a content limit of 114ch and an outer page limit of 120rem. Both limits
allow the layout to contract to the available viewport width.
Unsupported raw markup remains visible as literal source instead of executing.

Clients with local-file support receive named clickable links to both the HTML
reading view and the canonical Markdown fallback. Links appear as ordinary
hyperlinks, not preformatted code. Absolute paths accompany the
links as inline code for clients that cannot open local files, preserving path
separators that Markdown could otherwise interpret as escape syntax. The
question UI refers to the links already presented in session text rather than
repeating local paths. A viewing limitation does not
authorize uploading private audit material. Missing rendering tools require a
user installation prompt after preparation confirms host eligibility.
Unsupported hosts fall back directly to Markdown and do not prompt for
installation. Installation is never implicit; after an explicit
decline or a failed installation, the review uses Markdown and reports the
limitation. Other rendering failures also preserve the canonical Markdown.

Preparation verifies readiness by rendering a small HTML report with a Mermaid
diagram in the same environment used for the review. Installed files alone do
not establish readiness. Setup covers the browser's operating-system libraries,
fonts, and sandbox as well as the command-line tools. System package installation
requires explicit consent; setup does not disable browser or host security.
Incomplete browser-cache recovery requires separate cleanup approval and preserves
unrelated revisions and intentional Puppeteer configuration. A failed approved
installation produces recovery guidance rather than another generic installation prompt.

Report tools recognize Node.js installations managed by nvm even when the
invoking environment cannot find Node.js on `PATH`. They preserve
an active runtime choice and otherwise use the configured nvm default on
POSIX systems, without installing or switching Node.js versions.

## Findings

The finding-quality tenet is that each recommendation must stand on its own.

A finding explains what should improve, how the reviewer reached that
conclusion, why the improvement matters, and what action would address it. It
uses references available to the recipient and identifies the relevant content.
Each part contributes to this explanation without repeating the same context or
benefit; brevity does not replace evidence, uncertainty, or material trade-offs.
A verified, unjustified departure from an applicable guideline is sufficient
grounds for a finding within the review boundaries. The guideline's value is
assumed rather than independently reconsidered. The recipient need not share
that guidance: the consequence explains the undesirable outcome the guideline
helps avoid, without relying on private authority. Consequences include
clarity, consistency, correct usage, documentation, and maintenance concerns;
quantified harm or a demonstrated runtime defect is not required. Explanations
must not invent consequences or exaggerate their likelihood.

Finding descriptions, reasoning, consequences, and recommended actions support
multiline Markdown, including paragraphs, lists, and fenced code blocks. Reviewers
use this structure to make detailed explanations readable rather than compressing
each field into one paragraph. Section labels stand above their Markdown content.

Multiline finding prose permits tabs and line feeds but no other C0 control
characters. Finding titles permit no C0 control characters. This gives the
structured text and its Markdown rendering one visible interpretation.

Findings are advisory. The same eligibility rules apply to correctness,
security, preventive maintainability, documentation, organization, convention,
and style. Implementation effort, revalidation effort, and recurring
maintenance burden must be proportionate to the consequences avoided. A
disproportionate remedy is simplified; the finding is omitted when no
proportionate, actionable recommendation remains. High cost alone is not a veto
when the consequences warrant it. The finding states material trade-offs; the
maintainer retains responsibility for prioritization. Review and synthesis
preserve this policy rather than imposing an additional benefit threshold.

A stated design policy shows intent, not correctness. Preferring a different
trade-off alone does not support a finding. Evidence of a requirement conflict,
inconsistency, failure to implement the policy, or defect beyond the trade-off's
inherent cost or complexity still does.

Duplication is judged by root cause and remedy rather than by shared vocabulary
or location. Consolidation preserves every independently affected location.
Synthesis may elevate a pattern into a broader finding only when one coherent
explanation and action account for the underlying observations. This produces a
smaller, more useful review without making minority or unrecognized findings
disappear. Mutually incompatible remedies do not by themselves make either
distinct valid finding disappear. Synthesis preserves both existing findings.
A separate, supportable coordination finding may reconcile the recommendations
without replacing either source. When incompatible remedies remain,
the review makes that trade-off visible in the affected recommendations instead
of presenting them as independently actionable without qualification.

Phase 4 synthesis reads the complete set of immutable used focus-area
snapshots through `list-used-focus-areas`. It finds higher-level meta-findings
and never rejects or re-adjudicates Phase 2 or Phase 3 findings. It removes an
existing finding only when a surviving, newly appended `synthesis` finding
fully encompasses that source's scope and remedy and names the source in
`sourceFindingIds`. Native validation verifies that each removed identifier is named in
`sourceFindingIds` of a surviving `synthesis` finding before applying the
removal; unsubsumed findings remain for policy approval and human audit.

Before a reviewer writes up a finding, it performs a bounded check for nearby
evidence that could disconfirm the claim. The check uses directly relevant
content, contracts, discussion, and targeted follow-ups opened by concrete
evidence leads. It stops when no remaining source has plausible relevance to an
unresolved material premise, rather than at an arbitrary number of searches or
after expanding into a second review. Residual uncertainty remains visible in
the assessment. The check does not require a reproduced runtime failure.
Preventive findings remain eligible when the inspected evidence supports the
risk without a demonstrated failure.

The finding's identity survives audit, freshness checks, and
publication, so a decision always names the same logical recommendation.
Consolidated findings receive stable `F<n>` identifiers in positive decimal
order. Native tooling allocates each identifier monotonically and never reuses an
identifier after removal. Reviewer-stage identifiers remain internal; surviving
consolidated findings use the canonical namespace.

Every rendered finding presentation places the identifier before the authored
recommendation as `<id>: <title>`. Pull request headings, tracker item titles,
per-finding files, combined documents, self-review reports, audit documents, and
HTML audit reports use this same prefix. Rendering owns the prefix; writeup
workers supply the title without an identifier. Review summaries report counts
and execution diagnostics without restating individual findings.

## Audit and approval

The audit recognizes separate sources of approval. User approval binds the exact
claim the user inspected.

Findings needing judgment are presented together by default so the user can
assess the review as a coherent whole. The audit also offers an in-session
walkthrough alongside the applicable whole-document approval choices.
The document-audit question uses fixed wording and choice labels in a fixed
order: findings approval, findings and merge approval, then in-session review.
Only the PR identity varies; inapplicable choices and an inapplicable PR reminder
are omitted. Resumed and amended document presentations use the same format.
Selecting the walkthrough approves nothing. It shows the overview once, then
each undecided finding's complete rendered text before asking `Approve/Other`.
Approval applies only to that finding; rejection settles it, while clarification
or amendment keeps it open for another decision. Stable identifiers and recorded
verdicts preserve progress across interruptions without repeating settled findings.
Feedback remains verbatim and stays with the finding it concerns.

Before opening the audit question UI, the session text presents the audit
request and links to the audit documents with their absolute paths. For a pull
request review, every audit question repeats the PR number and full title, with
a clickable PR link labelled by that number and title in the preceding session
text. The reminder applies to both presentation modes, resumed or amended
presentations, and the final merge question, regardless of the publication
destination. The user can identify the review without scrolling back, and links
remain accessible independently of hyperlink support in the question UI.
In-session review places the actual finding text before each question instead
of requiring document access. Amended findings use the selected presentation
mode before requesting another decision.

Per-finding approval never grants merge approval. After the walkthrough settles
all findings, an eligible pull request review asks separately for the reviewer's
merge approval, including when every finding was rejected. Self-authored pull
requests and other destinations do not offer that choice. An interruption
preserves a pending merge question even when every finding already has a verdict.
Publication still waits for the complete audit and the freshness check.

Policy approval is a separate phase before the human audit, governed only by
`../auto-approval-rules.md`. The workflow partitions unclassified findings into
bounded, disjoint shards and classifies them through a rolling pool of at most
16 `ss-review-prep` workers. Each shard contains at most 20 findings and
targets 65,536 serialized bytes; one unusually large finding may stand alone.
Synthesis and policy-classification workers verify and read the complete used
focus-area snapshots before evaluating or classifying findings.

The review-work manifest defines the used focus-area set. Every unique
`focusArea` path referenced by an entry with `dispatch: "review"` participates,
in manifest order, even when its reviewers produced no findings. Separate
reviewer shards can share one snapshot path. An entry with `dispatch:
"excluded"` is outside the set because every reviewed file was excluded from
that focus area's scope. The coordinator and every worker use the same complete
deduplicated immutable path list. Workers page that list through
`list-used-focus-areas` rather than receiving it in dispatch prose, so
Phase 4 guidance and classification do not depend on a directory scan or
partial prompt payload.
Each worker consumes one v3 `autoApprove` assignment bound to the active shard
manifest and shard ID.

A worker may approve a finding only when an exact applicable guideline directly
motivates the finding and its recommended action. Incidental, uncertain, and
synthesis findings without that trace require the user's judgment. Each worker
publishes one validated multi-item decisions plan for its shard. It never
rewrites findings, writes the decision journal, manufactures feedback, or
approves a merge. The plan names the focus-area trace in every policy approval
and explains the missing or uncertain trace for `needs-audit`.

The coordinator commits completed shard plans atomically. Each pass binds its
artifact, active scope, historical review-work scope, optional checked capture,
session state, verified source identity and generation, review-work manifest,
used focus-area snapshots, shard payloads, and exact staging paths. Historical
worker scope remains authoritative for completed review work; only policy
classification may use a distinct active scope after a checked PR freshness
transition. That transition preserves mode, boundary, authorizations, and
trailing scope prose while accepting only an aligned refreshed source or merge
base. When review work was created from a PR capture or PR-identifying scope,
the refreshed capture must retain the persisted provider, repository, origin,
and PR ID. A stale or modified input rejects assignment and commit without
changing the decision journal. Exact
retries replay idempotently, while conflicting decisions reject the complete
commit. A confirmed stopped worker may contribute a valid nonempty partial
subset, but re-sharding begins only after every worker in the old pass stops
and all staged work is reconciled. A pass that records no new decisions stops
with a recovery diagnostic instead of looping.

The final read-only polling gate always completes Phase 5, including passes
with no shards. It defines `auditFindingIds` for the human audit and confirms
that no unclassified finding remains. `advance-review` reports only
`needsAuditCount` and the durable decision path for bounded coordinator
actions; the read-only polling gate remains the source of the complete
identifier list. Classification remains resumable and
never treats an unprocessed finding as approved or rejected. Findings needing
renewed approval after a substantive revision return directly from freshness
checking to the human audit without restarting this phase. Review diagnostics
distinguish policy-approved findings from user-approved findings, so automation
is never represented as user consent.

Rendering does not summarize or reinterpret a finding between audit and
publication. A destination may add location or provenance around the finding,
but the substantive prose remains the prose that was approved.

## Freshness check

The freshness tenet is that approval applies to a claim supported by a specific
body of evidence. It applies when the review is associated with a pull request,
where the content and discussion can move underneath an in-progress review.

After synthesis, before policy classification or human audit,
the review refreshes source and discussion and retires stale findings. The
presented text and resulting decisions refer to that checked snapshot, which
remains unchanged while awaiting the user.

Immediately before publication, the review again checks both dimensions that can invalidate its
conclusions: the reviewed content and the surrounding discussion. Changes to
the source commit or merge base can change the diff; new, edited, removed, or
resolved discussion can change whether a finding is novel or still actionable.
Each pass compares against the last checked snapshot. Unchanged evidence does
not require repeated semantic work. A publication preflight checks live evidence
again before writing; changed evidence requires revalidation, not a silent
snapshot substitution. Force-pushes follow the same rules as other movement.

Publishing PR-backed findings to a tracker requires the same checked evidence
binding as publishing them to the PR. Choosing another destination does not
permit replacing or omitting the reviewed snapshot.

Diagnostics distinguish reused authorship decisions, newly classified comments,
findings retired before presentation, and findings changed after audit. Human
response intervals are separate from agent execution time.

A finding invalidated by fresh evidence is retired. A strict narrowing that
only removes unsupported scope remains within the approved claim. A new
finding, an expanded claim, or a materially different recommendation returns to
the user. Anchors and impacted locations are attribution metadata. Moving an
otherwise unchanged finding to a valid anchor retains its approval automatically,
even when its previous publication location became invalid. Pure anchor and
impacted-location adjustments do not require another user decision.

Approval of a pull request merge is bound to the reviewed source commit and to
the audit boundary. Source-commit or merge-base movement alone does not require
another merge decision. When no finding needs another audit, the prior merge
decision remains in effect and an existing approval carries to the refreshed
source commit without asking again. This includes a refresh that retires every
finding. Any change that returns findings to the user also requires a fresh
merge decision, whether it comes from code or discussion. Missing or negative
merge decisions never become approval through revalidation.

## Focus-area reuse

Caching is an optimization and must be behaviorally invisible.

Equivalent guidance inputs may reuse a complete generated focus-area set.
Different inputs do not share one, and incomplete or degraded inputs are not
promoted as reusable truth. A source snapshot with zero configured user files
is a verified empty input. A nonempty snapshot whose complete expansion leaves
only reviewer-operation text publishes a separate verified empty map. These
empty outcomes remain distinct from failed or degraded preparation. A cache
miss, damaged entry, or unavailable cache
changes performance only; it never reduces coverage.
Selected repository instruction sources retain their repository origin so
identical instruction text from different repositories does not share expanded
guidance.

Preparation quality remains visible in the review diagnostics. This lets the
user distinguish ordinary reuse from degraded instruction expansion without
making cache behavior part of the substantive conclusions. Beside cache Hit/Miss,
diagnostics report the discovered user-scoped instruction-file count, including
zero when no external files were found. Built-in guidance and separately authorized
repository instructions do not contribute to this count.

The owning orchestrator (`ss-review` or `ss-autoreapprove`) completes Stage 1
source snapshotting and cache lookup. A validated cache hit completes
focus-area preparation without worker dispatch. On a durably confirmed miss or
`ValidationFailed` invalidation, the orchestrator dispatches
`ss-review-prep-nested` at Stage 2. The handoff carries the original session,
preparation identity, source directory, root mappings, and workflow-data
snapshot and cannot start a second source discovery.

Stage 1 creates one immutable `is/<8-hex>/` source revision, writes schema
version 2 `instruction-source-snapshot.json` at the session root, and then
commits schema version 4 `focus-area-source-identity.json` as the active source
authority. Stage 2 writes private work into `fa/g-<8-hex>/`, including one
write-once assembly at `a-<8-hex>/`. Generated output publishes into
`fa/p-<8-hex>/`; restored output publishes into `fa/c-<8-hex>/`. Schema version
4 `focus-area-generation.json` commits the selected revision and paths last.
Incomplete or superseded directories remain inert. No operation renames or
deletes a directory inside session state.

## Preparation overlap

Reference preparation and focus-area preparation run independently after the
native inventory and grouped inventory are complete. Once references finish
successfully, content-overview preparation may start while focus-area
preparation continues because the overview does not consume focus-area
artifacts. This overlap changes scheduling only: each assignment retains its own
prompt, failure, retry, generation identity, and recovery state.

Overview publication and reviewer dispatch remain the phase-1 completion gate.
They start only after every required preparation worker has succeeded and its
artifact is present; native grouping, focus areas, and the overview must also pass their
existing validators. References are prose and have no separate structural
validator. The initial overview therefore retains its existing external
publication point; the workflow merely prepares it earlier when its inputs allow.
Preparation timing remains diagnostic evidence and is not a performance claim
until a controlled before-and-after run measures it.

## Local data

Generated guidance and audit artifacts may contain repository-specific or
user-specific information. They remain in local session or user state. The
publication-ready initial overview is the narrow exception described above;
private guidance, captured discussions, audit findings, feedback, and decision
records are not included in that external report.

## Deterministic discussion capture

The discussion-evidence tenet is that prior feedback must be reproduced, not
retold.

Existing pull request discussion is captured mechanically and verbatim.
Comments are not summarized, truncated, reflowed, or normalized into different
prose. A failed or incomplete retrieval is reported as a failure rather than as
an empty discussion, because silently missing feedback would cause duplicate or
contradictory findings.

The capture includes discussion that a reviewer can act on. Withdrawn comments,
unsubmitted drafts, and service activity with no review content do not become
author feedback. Approval standing and pull request lifecycle decisions also
remain outside the review evidence; they belong to merge administration rather
than to understanding what reviewers said.

## Captured pull request context

Pull request context is the authoritative review record for the content snapshot
and discussion the review observed. Reviewers receive the same evidence
regardless of the hosting platform, and service limitations remain visible
rather than being filled with invented certainty.

One record supports deduplication, contextual follow-ups, freshness checks, and
safe delivery. This keeps every conclusion tied to the discussion and code state
that informed it.

## On-demand evidence reads

Complete capture and bounded agent reading are separate requirements. The
canonical JSON retains all captured evidence for deterministic validation,
comparison, and publication. It is a data store, not a document loaded into a
reviewer's context.

Agents access it through a local query interface: selected metadata,
conversation descriptors, targeted comments, literal text search, and
initial-to-refreshed changes. Every response has a fixed serialized output
ceiling and explicit continuation. Long bodies remain verbatim through
contiguous slices rather than being summarized or silently truncated.
Descriptors and search excerpts locate evidence; they do not establish what a
complete conversation concluded.

Reviewers discover assigned-file discussions, PR-wide top-level comments and
review summaries, and cross-file topic or symbol matches before raising a
finding. File selection is not evidence of absence: prior names, other-file
anchors, resolved or outdated threads, and global decisions may remain relevant.
Relevant conversations include later replies and edits, not just opening
comments. The meaning of that discussion and the author's intent remain matters
of judgment, verified against the reviewed content.

The same reading contract applies to the review orchestrator and every worker,
regardless of context size or phase. Readers select bounded work and retain
identifiers, evidence references, and decisions rather than accumulating page
dumps. Authorship classification and freshness change discovery cover their
complete selected sets in bounded batches. Metadata-only tasks, such as linking
an overview or binding merge approval, request only the needed fields.

The query interface bounds its own output; it is not filesystem access control.
Prompt policy prohibits raw capture reads, alternate-fetch bypasses, and
indiscriminate page accumulation. Programmatic consumers continue to receive
the complete canonical capture, so bounded agent reading does not reduce
publication or validation evidence.

## Authorship classification

Communication policy depends on who composed a comment, not merely on the
account used to post it. The model therefore separates **identity kind** from
**comment authorship**.

Identity kind describes an account as a person, a service, or indeterminate.
Comment authorship describes content as human, agent, or indeterminate. Service
identity and explicit agent markers can prove agent authorship. A person account
cannot prove human authorship because an agent may act through that account.
Azure DevOps comments identified by `commentType: "system"` prove agent
authorship and retain that marker as capture-time evidence. Azure DevOps
`VoteUpdate` threads do not enter review discussion. `PolicyStatusUpdate`
threads without live non-system comments are also omitted; mixed
`PolicyStatusUpdate` threads that contain a live non-system reply remain
queryable as `system` threads. Approval evaluation reads raw provider threads
when that authority matters.

GitHub reviews that contain only a vote, with no body text or inline comments,
default to human authorship unless the account establishes agent authorship.
Whitespace-only bodies count as empty. This rule also covers dismissed votes.
The workflow does not request human guidance merely because such a review has
no text to evaluate.

The review states only classifications it can support. Unresolved authorship is
examined rather than guessed, and every conclusion retains its basis so later
consumers can understand why communication policy treated the comment as it
did.

Semantic decisions are separate from immutable captured evidence. Current
provider-account and marker checks take precedence; a prior semantic decision
is reusable only for the same provider, repository, pull request, comment,
exact body and attribution inputs, and classification policy/schema.
Removed comments remain baseline evidence, not members of the current capture.

The classifier reads the verbatim text and attribution of every remaining indeterminate
comment through the bounded query interface. A metadata-only guess is not a
classification. Only that comment's body and attribution inform authorship.
A reading batch observes an unchanged effective capture; decisions are
applied only after its reads finish. Subsequent batches select the remaining
indeterminate comments afresh, without continuing an obsolete cursor.

## Reviewer registration

Registration is a visible signal that review is in progress, not a claim about
the pull request's quality.

It is additive and idempotent: existing reviewers and their state are
preserved, and repeated registration changes nothing. A platform that does not
allow an author to request themselves as reviewer is treated as a successful
no-op rather than as a failed review.

## Publication

The publication tenet is that a destination receives the approved review
without semantic drift or accidental duplication.

An explicit request for tracked work selects the tracker even when a pull
request exists. Otherwise, a pull request is the natural destination when one
exists; without one, the user chooses between tracked work and a Markdown
document. Filing tracker items is never implicit. The destination is settled
before audit rendering so the user approves the substantive form that
destination will receive.

Publication is mechanical rather than interpretive. It renders each approved
finding in full, places it using validated destination metadata, and reads back
what the service can attest. A summary reports the review outcome and execution
diagnostics without restating the findings.

Every pull request comment, including initial-overview links, finding comments,
follow-up replies, and the final summary, ends with
`ℹ️ Replies are not monitored. To discuss the comment, reach out via Teams.`
This line tells readers to use the direct support channels instead of opening a
discussion that the reviewer will not monitor.

Remote writes are not assumed to be transactional. The GitHub publisher keeps
each review transaction small. `MAX_GITHUB_COMMENTS_PER_REVIEW` is 50: reviews
with up to that limit retain the single-review experience, while larger reviews
publish as sequential batches.
Each non-final batch carries a concise header and submits as `COMMENT`. The
final batch carries its findings, the full summary, and the authorized verdict.
An `APPROVE` verdict is valid only after every earlier batch has been submitted
and verified.

GitHub submission uses GraphQL only. An ambiguous response starts bounded
delayed-commit polling with one `REVIEW_STATE` read per check. A submit-only
retry uses the same review ID after the publisher revalidates live authority and the staged draft. The
publisher keeps ambiguity sticky, never discards a draft after a potentially
accepted submit, and never re-submits after an accepted receipt. Verification
reads thread state in batches and accepts completion only when the exact
approved content, binding, and verdict are visible. Batched `nodes(ids:)`
thread reads reconcile receipts without one request per thread. Explicit
rate-limit refusals retain their established retry behavior because they prove
that the service rejected the write.

The schema-v4 publication journal gives pending publication a resumable
continuation boundary. With unchanged approved inputs and a valid
`publicationIntentDigest`, the publisher can resume an unsubmitted pending
draft (`draftDiscarded: false`), a verification-only failure after accepted
submission, or a stalled multi-batch publication. The resume mode is mutually
exclusive with pending-draft discard and batch-local discarded-draft resume,
and it requires an existing output directory. It verifies completed earlier
batches and reconciles the stalled batch before continuing. The workflow limits recovery to
two resume invocations for one batch without progress and `K + 2` total resumes
for a `K`-batch review. A batch-local discarded-draft resume restarts only the
discarded batch. The publisher archives the prior journal as
`publication-result-recovered-<timestamp>.json` and exposes that path as
`recoveryArchivePath`.

Legacy, incompatible, and non-resumable journals are preserved for manual
reconciliation. The workflow does not edit, move, delete, or replay them. A
user inspects and submits or discards a pending review in the GitHub UI, or
reconciles a review that is already submitted.

## Review publication

A pull request review keeps findings close to the changed content. New concerns
are placed on an appropriate changed file; follow-ups remain in the discussion
they answer. If an exact line anchor is unavailable but the claim still stands,
the finding becomes a file-level comment rather than being moved to an
unrelated line or discarded.

The review records no approval or request-for-changes verdict by default. When
the user explicitly approves the merge, that verdict is published with the
review. A reviewer does not approve their own pull request. On Azure DevOps,
approval preserves the account's existing required or optional reviewer status;
an account not yet registered as a reviewer is added as optional.

A pull request that closed while the review was running creates a new user
decision: deliberately publish to the closed discussion or deliver the findings
as tracked work. The workflow does not silently choose a less visible
destination.

After the final GitHub batch completes, publication checks each replied-to
thread before reopening it. The publisher treats an already unresolved thread
as complete and does not reopen a thread when external comments appeared after
the review reply. If the reopen mutation returns an ambiguous response, the
publisher reads the thread again and treats only unresolved state as completed
reconciliation.

## Tracker publication

A tracker turns recommendations into independently managed work. Each finding
becomes its own item so it can be scheduled, assigned, and closed without
coupling unrelated actions.

Each item is self-contained and carries the location and provenance a reader
needs without an open diff. The tracker is selected independently of the review
source, allowing a review from one platform to be filed on another. Repository
publication settings are proposed to the user, who confirms the destination and
required tracker metadata before anything is created.

For a pull-request review, tracker delivery remains bound to the checked capture
but does not exclude findings based on the pull-request diff. A follow-up link
can point to any comment present in its captured thread; pull-request replies
remain limited to comments that accept replies.

Tracker items are visible as soon as they are created and cannot be staged as a
single review. Delivery reports only items whose stored content has been checked
against the approved review. If a service rewrite is neither clearly equivalent
nor clearly different, the user decides whether the stored form is acceptable.
A partial run can leave real work items behind and is reconciled rather than
replayed as though nothing happened.

Azure DevOps receives work-item bodies as Markdown. Literal angle brackets in
review prose remain visible as text rather than being interpreted as raw HTML;
the adapter applies the destination-specific representation needed to preserve
them.

## Document delivery

A Markdown destination preserves the approved review as a combined local
document for manual delivery. It performs no remote write and creates no work
items. The user receives the persisted document rather than a conversational
summary, so the same approved finding text remains available outside the
session.

## Learning

Audit feedback is evidence about the review system as well as about an
individual finding.

Repeated rejection, removal, confusion, or missing guidance can motivate a
focused improvement to the relevant instructions. The skill, user-scoped
instruction files, and repository instructions are all eligible learning
targets. A change to copied review artifacts cannot substitute for changing the
original instruction source. When the original source path identifies one
owning Git repository, the change is proposed there; otherwise the review
reports the exact proposed change without guessing ownership. Each proposal
explains how the retained evidence traces to the original governing guidance
and why an edit at that source and section would change future behavior;
generated artifacts and downstream symptoms are not substitutes for that
placement. Learning inspects removed findings through the bounded native
listing helper, with index-backed source resolution when available, rather
than querying `findings.json` through ad-hoc scripts. Every proposal remains
subject to the user's approval and the
ordinary contribution process. Learning improves future reviews without
quietly rewriting the standard during the review that exposed the issue.

Phase 9 first validates a proactor handoff's durable Phase 8 identity and final
source commit. The native learning summary then projects manifest provenance,
deduplicated human evidence, removals, and observed process defects. When it
reports no learning signals and the user supplied no session feedback or
explicit learning request, the workflow skips the analysis worker and retains
the summary's evidence gaps. Otherwise, the learning worker analyzes that
summary rather than reconstructing its evidence from ad-hoc file scans.
After the user approves selected proposals, `build-learning-plan` derives the
approved plan from validated proposals, exact digests, targets, and optional
user adjustments. The orchestrator does not hand-author that deterministic
envelope.

After cleanup, native completion verification inspects the durable artifacts
for every phase and the selected delivery destination. Ordinary and self-review
delivery report success only when that verification returns a complete state.
