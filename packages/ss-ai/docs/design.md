# Skills utility design

## Purpose and boundaries

`ss-ai` supplies operations shared by the repository's skills through
one native executable (discovered on `PATH` first, with fallback to Cargo's
standard bin directory for non-login or non-interactive shells). It owns deterministic decisions and complete
service/file transactions. Agents own repository selection, checkout preparation,
review judgments, and human interaction.

## Validation boundaries

Workflow stages prefer free-form text when they rely on LLM output. Structured
CLI invocations and schematized JSON are limited to cases where deterministic
downstream processing requires them.

When an unavoidable LLM-produced output follows a schema, the immediately
following deterministic stage validates it and rejects invalid output. The
coordinator then repairs the output locally or re-invokes the LLM step that
produced it.

Deterministic logic, including `ss-ai`, emits records, manifests, assignments,
ledgers, snapshots, pointers, and receipts for consumers to parse and use.
Consumers do not otherwise validate the data set or format that `ss-ai`
produces. Parsing still rejects an incompatible persisted schema version.
Checks of externally mutable state, such as Git checkouts or remote providers,
checks of active pass, generation, or claim freshness, and ownership checks
before destructive filesystem operations protect separate workflow conditions;
they do not re-validate deterministic `ss-ai` output.

## Command-line contract

The executable exposes each command's inputs, accepted values, and important
conditional requirements through `--help`. Related paths use role-specific
names: context queries write `--input-diagnostics-path`, review publication
reads `--cache-diagnostics-path`, and self-review rendering reads
`--policy-decisions-path`. Existing-directory inputs fail with diagnostics that
name the corresponding CLI flag.

Query and worker vocabulary remains case-insensitive and uses canonical JSON
spellings when the utility persists a request. A metadata query accepts one
`--field`; callers issue another request for another field. A
`prepare-markdown --context-path` belongs to `--destination tracker`, and
`--policy-decisions-path` applies only to a consolidated self-review artifact
with complete policy decisions and no human verdict history. Audit feedback
requires one individual decision with no inline feedback and cannot combine
with policy classification.

The first consumers are `ss-review-proactor` for selection and confirmation
and `ss-review` for reviewer registration and exact Git comparisons. The
proactor may hand `ss-review` off directly or through delegated execution while
retaining user interaction and loop control. Registration does not approve a
pull request. The `ss-review` workflow owns review capture,
judgments, report rendering, and publication.

## Review source authority

The review coordinator owns one source selection per session state. It can select
a full pinned commit, a captured working tree with a recorded HEAD, or a
captured directory without Git identity. `review-source.json` is the authority
that binds downstream filter, review-work, and worker preparation to source
bytes. Source-dependent commands fail before claiming work when this record is
absent, incompatible, cleaned, not ready, dirty, or bound to a different
checkout. The `focusAreasStage2` worker is the sole exception: when its
verified instruction snapshot contains user instructions only, the assignment
may omit a repository checkout and carries null source bindings. This exception
does not apply when the caller supplies source expectations or authorizes
repository instructions.

Pinned commits default to an isolated detached worktree below a canonical
external platform data root. `SS_AI_WORKTREE_ROOT` or an explicit command
override selects that root, which the workflow rejects when it equals or
resolves inside session state. Managed worktree creation also rejects an origin
inside session state and a session located inside the origin's `.git` metadata.
The coordinator can explicitly reuse a clean matching origin checkout, but the
workflow uses an external isolated worktree when the origin has a different
HEAD or contains changes. It accepts
hexadecimal commit identities in either case, but records and compares their
canonical lowercase form. A clean source must
also contain initialized submodule checkouts at the recorded commits; an
uninitialized, mismatched, or dirty submodule prevents source verification.
Managed worktrees do not initialize submodules, so the coordinator rejects a
commit containing gitlinks before creating or moving one. A caller must prepare
an initialized clean checkout and reuse it explicitly for such a commit.
When the origin is a partial clone and the caller supplies a base commit for a
pinned change review, preparation prefetches every blob in the base-to-head
range before it exposes source authority. Existing-state reviews omit the base
commit because worktree checkout already materializes the reviewed tree. Git's
authenticated promisor fetch runs before unauthenticated worker reads;
preparation fails when any required blob remains unavailable.
Source refreshes publish the pending commit identity before changing Git state,
so an interrupted refresh can reconcile without confusing the old and new
generations. Cleanup removes only a verified coordinator worktree and never
deletes externally owned snapshot files.

Review workers read repository source exclusively from the verified
`SOURCE_ROOT`. They do not create or switch worktrees, run `git checkout`, or
mutate checkout state. Source-backed assignments carry `SOURCE_GENERATION`
and, for a pinned source, `PINNED_COMMIT`. A user-instructions-only
`focusAreasStage2` assignment omits these repository bindings and reads only
from its verified source snapshot.

## Policy classification scaling

Phase 5 prepares independent bounded classification work from one immutable
consolidated finding set. Each preparation reserves a fresh pass and binds the
artifact, active scope, historical review-work scope, optional capture,
canonical session state, verified source identity and generation, review-work
manifest, reviewed focus-area snapshots, destination journal, and every shard
payload to their exact bytes. The active-pass record selects one pass. One
cumulative `classification-shards/dispatch-ledger.json` spans every pass;
retirement never erases unresolved `claimed`, `bound`, or `uncertain`
attempts, and those attempts continue consuming reservation capacity.
Attempt identities include the pass identity, so one shard receives a distinct
name in each pass. A shard decision commit requires its dispatch attempt to have
confirmed termination. Rejected failed output releases the reservation without
accepting malformed decisions.

Workers classify one shard and publish a complete validated plan. Staged file
presence does not prove worker completion. Native ingestion accepts a declared
staged plan only after confirmed `completed` or `failed` resolution; a failed
worker may publish a valid non-empty partial subset. Exact staging-path replay
remains idempotent and progress counts only newly recorded decisions. Shard plans
contain only `auto-approved` or `needs-audit`, require a non-empty reason for
each finding, and cover the assigned IDs unless the coordinator explicitly
accepts a stopped worker's non-empty partial result. The coordinator commits
under the decision-journal lock after checking the active pass and all bound
digests. Exact shard retries leave the journal unchanged, while any conflicting
history rejects the whole commit. Direct non-shard decision commands remain
available for later human and policy transitions.

`ss-test-audit` consumes local repository content and produces a resumable
evidence trace. The native utility owns deterministic test and assertion
inventory, source provenance, bounded batch transport, and report validation.
The executing agent owns contract evidence selection and semantic
classification. The utility does not interpret source wording with a keyword
classifier or turn descriptive audit rates into a quality score.

## File-backed workflow inputs

Workflow coordinators keep runtime dispatch prompts O(1) with respect to
workload size. They do not copy variable-sized lists, verbatim command
templates, or cross-phase source-root and identity metadata into prompts, and
they do not depend on conversation memory or ad hoc SQL to reconstruct those
values after compaction. Producers materialize immutable files in session
state and pass only their absolute paths plus bounded scalar selectors.
Consumers parse deterministic `ss-ai` outputs directly. The next deterministic
stage validates any unavoidable LLM-produced structured input before use.
Small, bounded advisory instructions may remain directly in a delegation
prompt.

`worker-assignment` schema version 4 is the shared worker bootstrap for
preparation, filtering, review, automatic approval, and finding writeup.
It binds the phase's exact scope, shared documents, manifest, reviewer, queue,
continuation, and source snapshot through absolute paths. Source fields are
either all present for a repository checkout or all null for an eligible
user-instructions-only `focusAreasStage2` assignment. Initial and recovery
dispatches use the same assignment contract and carry no workload lists inline.
The `autoApprove` phase additionally binds one active classification pass
through `shardManifestPath` and `shardId`; workers resolve their exact shard and
page `list-used-focus-areas` instead of receiving focus-area collections
inline.
`FocusAreasContinuation` version 2 binds a retained generation to a tagged
artifact, status, or immutable batch outcome, a continuation stage, and a
generation-local source snapshot so an owner can resume without repeating
snapshot or cache work.
Assignment-backed commands verify caller expectations atomically before claims
and return one `source` projection. A compact dispatch names one native shell
command; static recovery and paging policy remain in installed worker guidance.
Attempt-local worker diagnostics record first activity without modifying shared
queue schemas, and review status exposes a read-only dispatch-telemetry projection.
Its `observationScope: latestClaimPerWorkItem` identifies metrics as one
observation per work item's latest retained claim, not as pool-wide attempt
history.

Rolling dispatch uses one closed schema version 2 `dispatch-ledger.json` for
each pool authority. Filter groups use the `filter-groups` ledger, reviewers
use the review-work ledger, writeups use the `writeups` ledger, and
classification shards use one cumulative ledger at the classification-shards
root. Each pool initializes an empty ledger before publishing its first claim.
Each claim batch carries a monotonic batch ID
and canonical receipt digest so inline and spilled responses bind to the same
immutable reservation. Claimed, bound, and uncertain attempts reserve capacity;
completed, recovered completion, failure, and confirmed abandonment release it.
An unbound batch blocks further claims until replay, binding, durable recovery,
quarantine, or explicit abandonment resolves it. The native ledger owns runtime
handle identity and reservation-cap accounting; coordinators do not maintain
parallel handle storage.

Granular `bind-dispatch`, `resolve-dispatch`, `reconcile-dispatch`, and
`validate-dispatch-ledger` commands expose explicit recovery operations.
`advance-review` supports filter groups, reviewers, writeups, and Phase 5
classification pools: it applies deterministic
reconciliation across every bounded page, computes one bounded next action,
records an inspectable transition journal, and leaves task execution and agent
judgment outside the native utility. Reconciliation inspection is side-effect
free unless the coordinator explicitly applies it.

`prepare-next-classification-shards` claims only unstarted shards from the
active pass, defaults its count to available capacity, and writes immutable
`autoApprove` assignments. Direct automatic-approval replacements use the same
ledger gate, so they cannot bypass reservation accounting. A Phase 5 batch
stores immutable pass identity and manifest digest; binding rejects a retired
pass while resolution remains available for earlier-pass attempts.

Reviewer replacements require an existing durable claim. Preparation retains
the coordinator queue transaction from replacement authorization through queue
publication and ledger commit, so no unclaimed reviewer can reserve ledger
capacity and concurrent replacements cannot both supersede one claim. Runtime
names can bind only claimed attempts; terminal and uncertain ledger states
remain unchanged during correlation. Failure evidence names its originating
attempt, preventing an old failure from terminating a replacement.

Incomplete work with no live reservation becomes an agent-judgment action
instead of an empty wait. That action carries bounded counts and samples plus a
durable artifact path rather than an unbounded failure array.

The strict version 2 `instruction-source-snapshot.json` records one immutable
source revision beneath `is/`. The version 4 `focus-area-source-identity.json`
commits that revision as the sole readiness authority. Focus
area generations retain an exact generation-local copy and check that it still
binds to the active snapshot identity before expansion or owner replacement.
Focus-area leaf assignments materialize their bounded reference,
categorization, shard, or finalizer inputs as typed files. Batch manifests and sibling dispatch
journals own a rolling pool of at most 16 leaves, including uncertain launch
ownership. Repeating an immutable assignment set returns its existing batch,
and active batches exclude overlapping work. Each intent returns an opaque
attempt token that later acknowledgement, uncertainty, and resolution
transitions must present with the bound agent identity when one exists.
Dispatch schema version 4 and verification-attempt schema version 5 preserve
completed reconciliation and every prior verification round. A map repair can
replace and remove chapters in one atomic map transaction, or remove redundant
chapters alone, while the map remains non-empty. Starting a later
verification round requires the active round's live ownership to drain and its
batch outcome to reconcile; a repaired digest additionally requires durable
reconciliation for every completed prior-digest shard. The native validation
boundary rejects stale round assignments, dispatch transitions, reconciliation,
and paging cursors. Reconciliation exposes a drain barrier before owner
continuation. The native
`list-used-focus-areas` reader
returns deduplicated, manifest-ordered focus-area paths in paged responses
bound to one manifest digest; Phase 4 synthesis and automatic approval load
those immutable snapshots before evaluating findings.

Review file enumeration and grouping are deterministic native operations.
`build-file-inventory` binds inventory entries to the verified `SOURCE_ROOT`
and emits typed `new`, `modified`, or `deleted` records with endpoint byte
sizes. `group-file-inventory` partitions that inventory once and preserves
oversized individual files as singleton groups. The review coordinator never
receives an LLM worker assignment for file grouping.

The Phase 1 leaf batch manifest owns the dispatch profile, reasoning effort,
and optional context tier but not a model override; the installed custom agent
profile owns the model for every Phase 1–5 dispatch. A coordinator that cannot
perform required native nested dispatch records only a bounded hand-back
request containing the batch path and digest, generation identity, gate, and
technical blocker. The hand-back never copies item lists or workload data.
The approved learning plan follows the same principle: native code binds each
user-selected proposal and adjustment to the exact validated proposal digest
and target authorization.

`verify-complete` proves terminal completion from durable artifacts rather than
a coordinator assertion. It distinguishes completed, paused, and escalated
states and validates the destination-specific publication evidence. A paused
or escalated state requires an explicit reason and reports completed and
incomplete phases without weakening the completed-state checks.

`prepare-next-writeups` and explicit writeup assignment preparation create
bounded Phase 2C attempts under the writeup ledger. Each assignment points to the existing
assessment and queue, so a dispatch prompt contains no finding body or
collection. The workflow also validates Phase 9 learning through file-backed
authority: the analysis worker receives the instruction source snapshot,
native code validates proposal bytes, the coordinator binds user-approved
changes to proposal digests in an approved learning plan, and application
workers receive only that approved plan path.

The `ss-ai` native utility materializes deterministic scheduling
`repository-schedule-plan`, delegated `proactor-handoff`, and correlated
`proactor-user-prompt` and `proactor-user-response` envelopes. Consumers parse
these deterministic scheduling, handoff, and correlation envelopes directly
without re-validation. Deterministic consumers validate unavoidable LLM-authored
inputs once at the boundary, derive values they already own, and reject invalid
data so the coordinator can repair it locally or re-invoke the producing LLM
step. The slim input contracts omit digests and identities that native code can
derive from immutable assignments and persisted state. These envelopes do not
grant authority by themselves: user gates, reservation ownership, and each
worker's role remain separate decisions.

Phase 3 adjudication ingestion validates every draft against its sibling
immutable assignment and authoritative candidate plan. Independent drafts for
bounded components enter the merge plan atomically. Drafts marked for
coordinator reconciliation or drafts with cross-draft finding overlap remain
in a structured pending-reconciliation manifest, so coordinator intervention is
limited to genuine component conflicts. Ingestion retains that manifest across
batches. A coordinator completes one buffered component with one strict typed
draft covering its full cluster set; explicit reconciled ingestion commits the
validated outcomes, removes only that component from pending state, and retains
an assignment- and digest-bound receipt. An exact retry against that receipt
confirms the outcomes already exist in the merge plan and acknowledges the
commit without appending again; any changed assignment, cluster set, or outcome
payload fails closed.

## Test audit scope and coverage

A test audit derives its audit ID from an immutable snapshot of the selected
working-tree bytes, scopes, file hashes, and line-level evidence. Git `HEAD`
is separate repository provenance when available; unversioned inputs use the
same snapshot contract without a Git revision. Rust inventory uses parser-backed
analysis with explicit fallback diagnostics. Common non-Rust test languages use
narrow documented patterns and do not claim exhaustive syntax coverage. Other
indexed languages remain available for contract evidence without an assertion
inventory.

Selected scope paths limit tests and assertions. A pinned Git-diff audit instead
binds one exact base/head pair, indexes all head evidence, and selects
complete live tests touched by exact edited lines during initialization. Diff
context, production-only edits, and pure renames do not select tests. Deletion
edits can select surviving tests through old-side spans, while wholly deleted
tests remain separate provenance and never enter live denominators. The evidence index independently
covers repository-wide text, so a narrow audit can still cite applicable contracts
outside its selected test tree without adding those files' tests to totals.
Local branch refs are the primary input and require no checkout or network.
GitHub and Azure DevOps PRs only resolve provider source and target commits into
that same comparison. Branch-only inference requires one reliable configured
integration upstream or one distinct ancestor branch; a same-name remote
tracking branch is only a mirror, and multiple ancestor candidates require an
explicit base.

Rust inventory retention and caller attribution are separate decisions. The
inventory retains test-owned runtime assertions and ordinary helper assertions
that have test-call evidence, even before every caller is known. Native
attribution accepts direct, unambiguous calls, including supported imports,
aliases, crate reexports, and qualified calls across files; unresolved or
indirect calls remain visible without becoming established native links.
Production compile-time guards without test context are not assertion sites.
The [Rust scanner implementation](../../../skills/ss-test-audit/docs/implementation.md#rust-caller-attribution-and-compile-time-checks)
defines the supported resolution routes. Recognized panic-expectation helpers
count once and suppress their deliberately triggered panic expression.

The normal agent transition records a classified batch and exports the next
batch in one local command. Related evidence searches can be grouped in one
invocation. Read-only operations use the immutable state snapshot. In working-tree audits,
commands that accept judgments or emit final reports verify current source
files; pinned Git-diff audits revalidate the retained immutable head bytes.

Rust discovery covers size assertions, compile-time trait-bound helper
invocations, and narrowly selected fallible-value `expect` sites. Ambiguous
expect-style candidates remain explicit in results and require semantic
judgment. Fixture and synchronization accessors are excluded rather than
promoted to checks merely because they panic on unexpected state.

The compact submission boundary accepts agent-owned semantic rows and
snapshot-bound evidence handles, with explicit equivalence, citation, and
caller choices for reuse. Batch and report results include compact presentation
surfaces and bounded completion counts, reducing the need for ad hoc JSON
projection and full-trace reads.

Workflow transitions distinguish continuation from completion explicitly.
Recording work never authorizes a final response. Only a successful final
report both completes the audit and permits its final summary.

The final report includes `index.html`, a self-contained source-and-evidence
viewer that opens under `file://` without a server or network dependency. It
embeds complete source from the audited scopes, keeps cited out-of-scope
passages, and presents tests, assertions, semantic reasoning, caller links, and
clarification requests without inferring missing explanations. It hides files
without tests or assertions by default, supports checkbox label filters with
OR semantics, resizable panes, and offline source highlighting. Unmarked
source does not imply review or coverage.

Persisted audit state and inventory use schema version 16 with rubric version 5.
Initialization binds an explicit contract-authority profile independently from
source and evidence identity. Exact revision-bound corrections can exclude
ambiguous fixture, fault-injection, and cleanup candidates while retaining
their source provenance and role in the immutable inventory. Corrections apply
before snapshot identity is committed; later readers reject incompatible state
rather than editing or migrating it.

Test-audit evidence remains snapshot bound while exposing complete bounded
documentation ranges, owner context, native caller spans, unresolved caller
candidates, reproducibility identities, and nonmutating consistency diagnostics.
Completed audits can be compared by source provenance, contract policy, denominator,
claim strength, callers, and test gaps without selecting a winner.

Profile authorities identify the scope and audience of documentation. External
tests require external documentation, while internal tests may also rely on
applicable internal documentation. Parent documentation can cover child
projects. Audited CLI help
can enter the immutable evidence index only through a profile that records the
command, build provenance, capture mode, and limitations; the auditor does not
execute the audited program. Help proves the displayed help surface, while
runtime behavior requires separate authority.

Classification receipts preserve predicate-based judgment provenance,
inspected authority rules, and missing premises. Native reports keep
structural completion separate from semantic completion: bounded evidence-free
counterexample samples require a snapshot- and accepted-journal-bound review.
Native state retains accepted review evidence and comparisons require the same
semantic completion proof. Pending reports remain visible in the offline
viewer with an explicit incomplete action instead of appearing finished.
Path-predicted or templated judgments require a fresh semantic audit.

Assertions count once at their source site. Rustdoc inline examples remain
searchable API-documentation evidence and never enter test or assertion
inventory. Tests with no counted predicate and shared helper assertions remain
visible in the test inventory. Every accepted
classification must match the audit ID (`auditId`) of the active audit and
the snapshot digest (`snapshotSha256`) of its stored source snapshot. A report
requires exactly one classification for every assertion and one row for every
test. The [classification boundaries](../../../skills/ss-test-audit/docs/design.md#classification-boundaries)
define the labels used in the rates. Label counts overlap without changing the
one-row-per-assertion denominator. No explicitly documented promise means a
site has no `Documented` label; no applicable contract check means all labels are
`Incidental` or `IntentionalIncidental`.

## Version compatibility

Sessions and persisted workflow state belong to the utility version that creates
them. Use the same utility version throughout a session. Do not add or retain
cross-version readers, migrations, or recovery paths. Read-only recovery,
including readback of an uncertain remote effect, is not an exception.

Readers reject incompatible schemas without changing the stored state or
performing provider effects. Same-version interruption recovery retains its
normal validation and authority boundaries; it does not authorize loading an
incompatible record format.

## Reapproval discovery

Discovery limits the supplied repository to open PRs with review history from the
authenticated account, excludes account-authored PRs, ignores drafts, and narrows
that set using the shared commit-recency rule before reading approval authority,
full approval history, discussions, or Git content. PRs without any review by that account do not enter
the run. A review without an approval remains eligible for inspection and
receives its corresponding decision.
Discovery retains complete candidate enumeration when GitHub Search exceeds
its result cap and verifies ADO reviewer assignments using actual account-owned
review activity before admitting candidates.
Old PRs require no per-PR agent work; output exposes aggregate exclusion counts
and bounded pages of recent candidates or explicit failures.

A run binds the repository, authenticated account, trusted significance policy,
and intended dry-run mode. Interrupted discovery resumes only unfinished
recency work. Existing evidence stays intact; a fresh scan uses a new run.
Drafts do not enter the inventory, counts, or results. A PR found to be a draft
during inspection, refresh, or publication preflight is removed from the run. Pending reads, per-PR
failures, and scope failures remain distinct from complete no-work results.

Discovery never changes remote state, with or without the dry-run flag.
Recent candidates are `assessmentRequired`, not approved or complete.
Assessment and publication must establish their own complete, fresh evidence.

## ADO approval inspection

Inspection consumes only recent, nondraft discovery entries. It binds
immutable provider observations to the run's account, repository, and policy.
Two complete service observations fence potentially material source, decision,
discussion, iteration, and reviewer-policy evidence. Material movement is an
explicit recoverable stale condition. Captures retain focused evidence rather
than provider presentation or bookkeeping. Stable scope, account attribution,
human discussion, and effective approval authority remain guarded; project
revision counters, profile changes, reactions, and merge-job progress do not
cause staleness. Needs-review notice recovery can use discussion-only readback.

Structured vote events, current reviewer state, source iterations, and applicable
reviewer policies establish approval standing. Ordinary build, status, required
reviewer, and other merge policies do not invalidate an individual's vote.
An individual's contribution to a reviewer group remains an individual vote.
Retained positive votes can require assessment when a policy requires fresh
iteration approval. The approving event and its source iteration form the
assessment anchor. This classification does not claim that aggregate merge
requirements are satisfied.

Reviewer removal, declines, withdrawals, and negative decisions prevent using old
authority. Inspection replays participation and vote events chronologically:
a later direct approval establishes new authority after a decline; undoing the
decline alone does not. Changing whether a reviewer is required updates metadata,
not approval authority; existing and later votes still govern the decision.
Missing reset causality, unknown policy settings, and
uninterpretable history are explicit tooling failures, never successful unresolved outcomes.
Current reset settings and a later push alone do not prove why a vote is zero.
Routine untyped system notifications do not change approval standing or supply
vote-reset authority.
Structured bulk vote resets withdraw authority only for explicitly identified
reviewers. They never establish approval or permission to renew an older vote.
Target-branch change notifications likewise supply no approval or reset authority.
Current target and applicable policy evidence still govern inspection and
publication freshness; the approving source iteration remains the assessment anchor.

Deleted ADO threads and comments supply no approval, withdrawal, or pending-review
authority. Inspection ignores their removed payloads and retains the returned
records in its snapshot. If no applicable approval survives, inspection reports
`noPriorApproval`; deletion-related gaps in otherwise present authority produce
`ineligible` with reason `approvalEvidenceDeleted`. Neither outcome permits renewal.
Surviving explicit decisions and pending reviews still prevent automatic renewal.

Inspection does not create or renew approvals. It reports authority outcomes
and leaves failed evidence explicit. Stale evidence permits bounded refresh
within the run rather than terminating the PR's work.

## GitHub approval inspection

Complete submitted reviews, service dismissal events, and effective branch review
requirements establish current standing. A dismissal cause identifies the invalidating commit, not the
approved baseline. Later account-owned approvals replace earlier authority;
comment-only reviews leave it unchanged, including when GitHub omits them from
the timeline. Negative decisions and removal of the account's review request
prevent reuse of the old approval.

Dismissals remove approval authority. Only service-proven source-change
invalidation permits renewal assessment; other dismissals are ineligible.

GitHub can retain an `APPROVED` review while requiring approval of the most recent
reviewable push. When effective classic protection or an active organization or
repository ruleset requires last-push approval, an approval bound to an older
source revision requires cumulative source assessment. A review on the current
source remains valid. Different source commits without that requirement do not
establish expiry. This classification preserves the account's existing authority;
it does not assert that aggregate merge requirements are met or identify the last pusher.

Inspection preserves pending human reviews and captures current discussion.
Proven commit-caused invalidation permits source assessment, not immediate renewal.
The provider's applicable approval supplies the source baseline, regardless of
how that approval was submitted. The [reapproval contract](reapproval.md)
describes the provider evidence.

## Reapproval assessment and publication

An isolated bare Git store supplies exact provider-approved/current source
trees, including force-push removals, paths, modes, and opaque content.
No reviewed code executes. Target-tip advancement alone does not affect
eligibility or assessment.

Native commands select the installed policy, assessment contract, and
discussion, expose bounded source reads, and require exact per-change and
cumulative judgments. Required source documents contain every changed hunk and
operation, with exact endpoint bindings and initial surrounding lines. Complete
captured sides remain available; an assessor requests exact line ranges when
the initial patch does not establish behavior or interactions. Every requested
range becomes required evidence. This reduces unchanged input without removing
paths, merge-derived changes, or force-push removals from the comparison.
Selecting enough context remains the assessor's responsibility; native coverage
proves complete delivery, not semantic sufficiency. Model-visible discussion retains descriptions, review and
comment bodies, authorship, threading, and source locations. Identical inline
excerpts share one text entry without merging their comments or revision bindings.
Each retained comment identifies whether the authenticated account authored it;
unknown actor identity remains distinct from another account's authorship.
Native extraction also retains qualifying requests authored by that immutable
account across GitHub inline comments, review bodies, and top-level PR comments,
and Azure DevOps non-system inline or general thread comments. A request may
authorize only a change whose authoritative fixing commit service timestamp is
strictly later than the request's latest content timestamp. Missing provider
chronology, post-fix edits, rewritten history, bots, external reviewers, and
display-name matches fail closed. Eligible requests receive a snapshot-bound
immutable document and exact delivery receipts.
GitHub's 1C model trusts normal-push Git committer dates when local Git and the
pull-request timeline agree; a force-push event supplies the service timestamp
only for commits reachable after the push and not reachable before it. Missing
or locally unprovable pre-push ancestry fails chronology closed. Azure DevOps
binds chronology to the earliest post-anchor iteration that preserves a commit
through Git ancestry. Every self-authored exemption binds one exact
`fixingCommit`.
Approval history reconstruction stays in native evidence rather than consuming
the assessor's context. The skill assigns each PR's semantic assessment to a fresh
GPT 6.2 Sol worker with medium reasoning and regular context. The orchestrator
receives decisions rather than source or discussion evidence.
Workers receive bounded batches of independently addressable evidence pages.
Transport fragments do not require semantic notes. Workers group changes with
shared substantive conclusions using native-issued snapshot-bound short references.
Native code derives exact per-change coverage, evidence bindings, and replacement
bookkeeping. Workers provide one final synthesis of independently reasoned combined
effects, material discussion and its disposition, and unresolved concerns.
Native code validates and completes that synthesis atomically on direct paths,
or retains it pending bounded, parallel user-scoped focus-area batches when
applicable guidance is bound (see [automatic reapproval](reapproval.md#evidence-and-publication)).
Each batch owns at most four areas and a `48 KiB` combined-document cap; up to
sixteen attempts may be live. The ledger persists each area's measured byte
size so journal validation reconstructs the deterministic partition without
reopening guidance files; preparation and assigned reads still verify their
exact bytes. The native coordinator accepts results in deterministic queue
order and completes immediately when that accepted prefix reaches a strong
violation, without waiting for later in-flight batches.
Recommendations and optional best practices do not trigger rejection.
Discussion
notes, check enumeration, and per-path essays are not prerequisites.
Any significant or uncertain change or unresolved concern prevents renewal.
Digest-bound dependencies invalidate affected judgments when their inputs change.
Serialized evidence and metadata pages have a byte budget as well as item and
character limits.
Full synthesis requires complete readable evidence. Delivery or context
failures remain unfinished work and cannot authorize a needs-review notice;
genuine uncertainty after examination still prevents approval.
Complete delivery cannot prove comprehension. A cumulative set that exceeds
regular-context examination remains explicitly incomplete. The The retained per-PR budget bounds content examination, native commands, and
worker reservations across interruptions and stale recovery, leaving time for
freshness and publication. The work allowance is eight minutes plus ninety
seconds per bound focus-area batch, capped at twenty-four minutes, followed by
a one-minute publication reserve. Discovery, inspection, and focus-area
preparation remain outside that budget. Native diagnostics report
`phaseTimings` with serialized wall-clock intervals separately from cumulative
parallel worker operation durations.
Timeouts identify slow assessment work so maintainers can improve workers or
tooling. Native full or partial completion freezes the assessment's elapsed
time. A parent noticing a timely result late does not make the assessor slow,
invalidate its completed judgment, or produce an assessment timeout.
Completed idle time does not consume a later stale-recovery assessment's
remaining budget. Each finalization attempt has its own bounded freshness
window; a slow finalizer reports a publication timeout, not an assessor timeout.
An examined significant change can complete a partial refusal with explicit
partial coverage and all requested context delivered. Unexamined evidence
cannot itself become significance, and partial completion never permits approval.
Only complete insignificant work can become a live
publication; dry runs end without remote writes. Unknown content and
insufficient evidence cannot become success-shaped empty work. The policy permits
renewal unless cumulative changes substantially affect user-visible behavior or
usage, likely introduce a material correctness or performance regression, or
strongly violate an applicable user-scoped focus-area guideline. It also requires renewed review when
more than 10 account-owned review comments receive no response or only rejection
or deferral responses, because that volume prevents confidence that raised
findings were meaningfully addressed. Minor API reorganization is not
significant by itself, and the policy does not restrict edit categories.
For one directly implemented, eligible self-authored request, the requested
effect and necessary supporting edits are not significant solely because they
change behavior or public API. An eligible request also takes precedence over a
conflicting user-scoped focus-area guideline for that exact change. Wrong or
incomplete implementations, regressions, excess scope, and unrelated edits in
the same file remain subject to ordinary significance. Every accepted exception
records the provider request, account, change, effect, rationale, and optional
focus-area chapter override. Shared focus-area artifacts remain PR-independent.

A significant or uncertain live assessment produces an attributed standalone needs-review
comment with a hidden marker. The comment contains a readable list of reasons
for withholding renewal, not a PR summary, coverage caveats, or workflow
diagnostics. The utility then clears the account's captured positive approval:
GitHub dismisses its retained approving reviews; ADO removes its captured
positive reviewer assignment. This restores ordinary proactor admission when no
other reviewer assignment exists. Already-dismissed approvals and absent ADO
reviewers need no write. The utility does not cast negative votes or change
another account's decisions or assignment. Independent later approvals
supersede the refusal and remain intact. ADO cannot atomically condition a
removal on the prior reviewer state, so a concurrent human decision can race
with the request. Reset failures remain explicit even when the comment exists.
Future runs retain that decision without another
source assessment or duplicate comment. A strictly later approval by the
authenticated account expires older markers; another account cannot reset them.
Uncertainty retains its explicit failure diagnostic;
posting a notice does not turn the assessment into success. Dry runs never post notices
or clear approvals.

Every in-range candidate appears in the skill's final linked summary with its
decision. Separate new reviews remain visible across invocations.

The utility checks source and authority before submitting an approval. GitHub
submits an explicit-commit approval; ADO submits the current positive vote.
A successful provider response finishes the operation without later provider
calls. Errors are reported without automatically repeating the request.
ADO's vote API does not bind the write to a source commit, so a concurrent
source change can race with submission.
Needs-review notice readback remains available after PR closure or draft conversion.

Staleness before any attempted remote effect permits two recovery attempts per
PR after the initial attempt. Native refresh reacquires complete current evidence
and authority, discards obsolete judgments, and requires a fresh isolated
assessment when eligible. Repeated movement produces explicit retry exhaustion.
The assessment budget survives interruption and begins when content examination
starts in `prepare`; discovery, inspection, and cached or uncached focus-area
preparation do not consume it. Stale refresh pauses active examination time
and resumes it after refreshed focus-area readiness.
Approval and notice preflight still require fresh authority and source evidence
within their finalization window. A failed approval request does not trigger an
automatic retry in the same attempt.

## Git comparisons

Shared Git commands compare full immutable commit IDs already present in a
local repository. They compare the exact endpoint trees, not a three-dot
source range, and leave the checkout unchanged. Missing objects and incomplete
diff evidence are explicit failures.

The comparison reports changed paths and complete unified hunk ranges,
including hosting-service context lines. File names preserve case, Unicode,
spaces, and literal backslashes. Git's external diff and text conversion
programs cannot replace source evidence. The review workflow retains ownership
of deciding whether a finding falls within those ranges.

## Local review context

Capture creation reads provider evidence into an immutable document and a
separate authorship sidecar. A refresh validates its comparison before provider
access and reuses classifications only when their evidence still matches.
Creation reports bounded counts and does not change remote review state.

Local context commands read captured pull request evidence without contacting
the provider. They select bounded pages of metadata, discussion, search
results, or changes between captures. Saved requests bind their selectors and
capture identities, replay the last page by default, and require an explicit
continuation or restart. Authorship decisions remain separate from captured
evidence. Invalid or changed inputs produce errors rather than incomplete
results.

## Semantic review filtering

Review preparation snapshots the scope, overview, inventory, file groups, and
lossless focus-area applicability guidance before reviewer dispatch. The
precursor matrix records an explicit decision for every focus area and file
group. A worker may exclude a group only through its scoped semantic decision,
and a complete matrix seals into one immutable handoff.

Focus-area preparation binds reference expansion to one isolated active
generation. A late normative referral reopens that unpublished generation
without crossing the generation fence, returns expansion to an unknown state,
and invalidates the earlier semantic verdict. Fragment-qualified target
references preserve section-only imports independently from whole-file
references. Semantic verification uses bounded map and rendered-artifact
inspection; the verifying worker records chapter observations against exact chapter digests and the current generation.
Concurrent shard records merge under one generation-wide lock order and retain
append-only omissions until an independent finalizer explicitly clears them.
Assignment-backed verification binds every record to the immutable shard or
finalizer assignment that owns its draft input, including its map digest,
categories, and target chapter digests. The command rejects stale records after
repair and requires matching assignment identity instead of accepting an
arbitrary result path.
Publication accepts only a clean record with full current chapter coverage, no
current defects or omissions, and a fresh summary, or an explicitly confirmed
clean empty map. Observations remain append-only by chapter and observed digest;
only the latest observation for the current digest is effective.

The owning orchestrator completes instruction-source snapshotting and cache
restore before any generation worker starts. A successful snapshot binds an
identity even when it contains an empty source tree; cache restore rejects
empty inputs. `ss-autoreapprove --user-instructions-only` treats
`externalFileCount == 0` as a verified empty focus-area set and skips restore
and generation. `ss-review` retains built-in focus-area guidance and therefore
continues through cache restore. The snapshot record persists `sourceDirectory`,
`roots`, and optional `repositoryRoot` with the snapshot identity so later
worker assignment binds to the exact tree.

Focus-area generations use write-once directories beneath `fa/`: active work
uses `g-<8-hex>`, generated publications use `p-<8-hex>`, and cache restores
use `c-<8-hex>`. A generation assembles each verified rendering into
`a-<8-hex>/`. Schema version 4 `focus-area-generation.json` is the only
readiness authority and commits the active skeleton path and publication
revision and their paths last.
Readers ignore uncommitted revisions. Published generation seals prevent late
generation-local mutations without requiring parent-session locks.
`create-review-filter` resolves the active publication from `--session-state`;
callers may supply `--focus-area-directory` only for a standalone copy outside
the session's `fa/` tree. A published generation with degraded reference
expansion remains usable for ordinary review; autoreapproval consumers apply
their stricter complete-expansion requirement.

Cache restore exposes one durable `RestoreOutcome`: `pending`, `hit`, or
`confirmedMiss`. A cache-hit validation failure can move `hit` to
`confirmedMiss`; other transitions do not revive a completed restore.
Generation requires the confirmed-miss outcome for the exact
`preparationIdentity` and runs
`begin-focus-area-generation --preparation-identity`. The command rejects a
pending restore, a cache hit, a stale identity, an unsealed active generation,
and a published generation. It supersedes a sealed but unpublished active
generation so an interrupted publication cannot wedge a new preparation. A
cache miss or `ValidationFailed` invalidation reaches confirmed-miss state only
after the diagnostic record is durably written; this ordering prevents a
worker from generating from an uncommitted restore decision. An initial
`worker-assignment --phase focusAreas` applies the same confirmed-miss and
identity gate, while a retained-state owner replacement continues its
already-active generation.

Preparation distinguishes a conservative `necessaryPathScope` from a complete
path-only `pathScope`. Consumers can reject a focus area before queueing only
when every applicability alternative has an effective necessary path scope and
no changed path matches it; semantic uncertainty remains conservative. Native
skeleton preparation extracts true frontmatter and structural preamble,
preserves substantive headingless guidance as chapters, derives canonical
unchanged-direct provenance, and partitions categorization into write-once
assignments. The rendered chapter body and inherited local context are implicit
evidence; only external or inherited declarations require explicit spans.

Review work schema version 4 consumes that sealed handoff without evaluating
filesystem globs. It retains selected groups for review and materializes
excluded groups as completed file assessments with the filter reason. A focus
area with no selected groups produces one complete empty reviewer shard,
while an entirely pruned review produces a valid empty dispatch queue and
continues through delivery with no findings.

The coordinator filter and focus-area queues use schema version 2 and persist
`claimed` records. Batch claim commands prepare deterministic worker attempts
atomically; uncertain launches remain slot reservations until reconciliation
against live tasks and durable state proves their result. Single-item
replacement preparation updates the existing claim in place. The native commands preserve the same review-work schema version 4 handoff, and all
manifest-level writeup discovery remains read-only and requires whole-manifest
Phase 2B detection signoff.

Worker assignments use schema version 4. Their dispatch prompt is an opaque
bootstrap that coordinators forward verbatim; it does not expose document
descriptors or paths for rewriting. The materialized prompt document carries
the full recovery, native file I/O, and spill-reading policy. The native reader
publishes a complete document manifest and live observational status for review
checkpoints and writeup staging files. A status snapshot reports access and
JSON validity without claiming ownership of the path.

Phase 2C writeup assignments bind one reconciled `(reviewerId, writeupId)` to a
deterministic staging path. Batch preparation requires the coordinator to
name those pairs explicitly, preventing an uncertain active writeup from being
silently redispatched. Phase 3 adjudication assignments bind a complete
authorized cluster set and scalar connected-component metadata, then resolve
every union finding ID to its reviewer artifact before a worker starts.
Bounded components use one grouped assignment. Oversized multi-cluster
components use bounded per-cluster assignments with one `componentId` and
require coordinator reconciliation. Workers publish private outcome drafts;
they do not mutate the shared merge plan.

Instruction-source snapshots copy sources into a fresh `is/<8-hex>/`
revision, write schema version 2 `instruction-source-snapshot.json` at the
session root, and then commit schema version 4
`focus-area-source-identity.json` to activate that revision. Readers return no
snapshot for absent, invalidated, or stale identities. Failed refreshes
invalidate the active identity before discovery so stale roots never survive.

Phase 9 learning reads one schema-version-1 `learning-summary` projection.
Human verdicts, feedback responses, removed findings, and observable process
defects can produce learning signals. Missing retry history and optional
evidence remain explicit `evidenceGaps`; absence never proves that unrecorded
work was clean. Learning-summary publication rejects output paths that directly
name or alias any evidence input. A run without human, removal, or process
signals can skip the learning-analysis worker unless the user explicitly
requests that analysis.

## Local finding artifacts

Local finding commands maintain reviewer artifacts, their finding history, and
consolidation plans without contacting a provider. `fileGroupJournal` schema
version 7 signs off Phase 2B detection per reviewer shard through
`detectionStatus`, independently of whether the shard produced pending writeups.
Reviewer artifacts use schema version 3 without a reviewer-level completion
state. Phase 2C signs off each `(reviewerId, writeupId)` by publishing the
artifact and its receipt before marking the journal entry materialized. A
receipt present while the journal remains pending is replayable and blocks the
Phase 3 whole-manifest gate until replay completes.

Review status is an observational boundary. A filter, detection, or writeup
query never advances queues, publishes decisions, or repairs artifacts. A phase
is complete only when its queue is exhausted and every required durable
completion record passes the final validation boundary. Pending claims remain
replayable in-flight work rather than corruption.

Reviewer appends require a queue path and writeup identifier; direct append
operations remain available only for consolidated or synthesis artifacts.
Identifiers remain stable through updates and are not reused after removal. The
review workflow keeps coverage validation and audit decisions separate from
these local operations.
Finding prose diagnostics identify the field, control character, or title
limit that needs correction.

Phase 3 index and consolidation commands can require a review manifest, which
enforces Phase 2B detection signoff and complete Phase 2C writeup materialization
before reading reviewer artifacts. Standalone calls without a manifest retain
their local utility behavior. Candidate generation partitions every individual
cluster with more than twelve unique findings. Adjudication computes connected
components over finding-ID overlap and groups each component when it contains
at most six clusters and twelve unique findings. Larger connected components
fall back to per-cluster workers tagged with the same scalar component ID;
the coordinator reconciles their drafts before plan append.

The multi-cluster finding reader returns the deterministic deduplicated union
of its authorized clusters with explicit cluster-membership metadata.
Consolidation requires merge candidates and a complete Phase 3 adjudication
plan. Each candidate cluster must record either a merge outcome or an explicit
keep-separate outcome before the command publishes a consolidated artifact.
Merge outcomes bind their source findings to the claimed candidate clusters
through connected pair support. Keep-separate outcomes bind the exact candidate
finding set so changing the candidate plan cannot transfer the decision to new
findings. An incomplete plan reports the unadjudicated cluster indices and
finding IDs without replacing existing output.
Publication destination is part of finding identity during consolidation:
candidate validation separates new-comment findings from existing-thread
findings and between existing threads, while merge and source-backed synthesis
validation requires every source and the authored result to use the exact same
thread and opening comment. A homogeneous existing-thread destination can be
inherited when the merged or synthesized content omits it. When capture
context is supplied, consolidation and synthesis append validation check each
final inherited destination.

Finding inspection resolves persisted finding identifiers inside validated
artifacts without deriving identity from filenames. Removal history retains
removed records and optionally resolves original reviewer provenance through
the finding index; unresolved consolidated source IDs remain explicit.
`workflow remove-finding --require-subsumed` validates the complete removal
batch against the artifact's surviving findings before publication. Every
requested source must still exist and appear in `sourceFindingIds` of at least
one surviving `synthesis` finding; a failing request publishes no artifact
change. Ordinary removal without the flag remains available for operational
freshness retirement.

Local audit commands maintain append-only finding decisions and verbatim
feedback, and bind merge decisions to the reviewed pull request and source.
Approved projections require settled decisions and retain the evidence binding
needed for freshness checks. Shared Markdown rendering supplies the same finding
prose to audit and publication without granting approval or contacting a provider.
Individual decision input accepts mixed case and surrounding whitespace while
stored decisions use the canonical vocabulary.

## Final review publication

Final review publication checks fresh provider evidence and binds every
file anchor to the reviewed provider revision before remote review effects.
Azure DevOps accepts the current and original paths from each iteration change,
so right-side additions and edits and left-side deleted-file anchors resolve
against the same change identity. Publication refuses unresolved or conflicting
anchors before creating comments or changing the merge vote.

The publication journal records each remote effect and readback. Azure DevOps
publishes and verifies findings before casting a separate approved vote, then
posts the summary. A failure after an effect preserves successful receipts and
requires reconciliation rather than hiding or replaying an uncertain write.
GitHub reviews split at the service's bounded review-transaction limit. Every
non-final batch submits as a comment-only review; the final batch carries the
full summary and authorized verdict. A later batch starts only after the prior
batch's comments and submission have been verified. Submission uses GraphQL and
bounded read-only state polling; an uncertain accepted write is never sent a
second time merely because its final readback failed. Recovery binds the exact
publication intent and verifies completed batches before filtering only their
proven self-contributions from the live evidence comparison.

Schema-version compatibility remains strict. Pending-publication recovery
accepts only supported in-progress boundaries and reconciles the existing batch
without discarding a possible submission. A definite start refusal can resume
when no draft or other provider effect was created. Discarded-draft recovery
preserves verified completed batches and restarts only a failed local batch
whose pending-draft evidence remains internally consistent. Both recovery
modes archive the prior journal before changing them. Recovery also restores
only proven self-reopen state when the journaled reply is otherwise the sole
change. Thread follow-up runs after every batch succeeds and allows other owned
replies before refusing a reopen when later human interaction appears.

## Tracker publication

Tracker publication files approved findings in an independent GitHub or Azure
DevOps destination and verifies each item before creating the next. An Azure
body rewrite can pause publication for explicit acceptance bound to that item
and its exact approved and stored bodies. Continuation retains the destination,
metadata, and remaining plan. Azure area paths identify the same destination
regardless of casing; continuation preserves their recorded spelling.
Creation receipts retain known item identities before content readback.
Readback failures preserve these coordinates for reconciliation without
authorizing creation replay. Azure collection identity uses the URL origin and
decoded, case-insensitive path segments, including when validating parent work
item links.

## Review reports

Report commands check and install prerequisites and render a Markdown document
as an HTML reading view using assets from the active review skill. Readiness
requires an HTML and Mermaid rendering probe, not just tool discovery. Installation
is explicit and separate from checking and rendering. Report rendering does not
grant approval or publish review content; the review workflow retains its
Markdown fallback and publication decisions.

## Worker inputs

Local worker commands prepare phase-specific assignments from the active skill
assets without granting orchestration or human decision authority. Workers read
registered Markdown through bounded, integrity-checked pages with explicit
continuation. Canonical pull request captures remain selective query inputs.

## Functional areas

Skills invoke named commands and consume complete JSON results. The command
and record contracts live in the [package reference](../README.md).
The Cargo inventory reads local workspace manifests without provider
authentication. It reports dependency declarations and can atomically publish
the complete inventory for later skill processing. Bounded query delivery
distinguishes workspace declarations from every package dependency section,
including sections in a workspace root that is also a package. Oversized
results retain their exact JSON in spill files; bounded spill readers can
reconstruct files whose individual JSON lines are too large for line-oriented
viewing. Internal libraries are not a supported SDK.

- [Review selection and confirmation](design/review-selection.md) reserves
  eligible work and verifies ownership before the calling skill proceeds.
- [Reviewer registration](design/reviewer-registration.md) records participation
  without changing review judgments or existing reviewer state.
- [Automatic reapproval](reapproval.md) assesses source changes from the
  provider-selected approval baseline.

Each area owns its complete operation rather than exposing a sequence of
service requests for an agent to assemble. Provider differences stay within
the utility; callers use the same command and result conventions.

## Persistence and failures

Operations use explicit repository coordinates and the authenticated account,
not the current checkout or a display name. Required service evidence must
be complete before it can justify a decision.

Each skill run uses one installed version of the utility. Different versions
are not required to share records or locks, even when runs share a session or
host. An upgrade can change commands, record formats, and storage locations.

Proactor readers require the current selection-journal format (see the
[README journal schema](../README.md#journal-and-result-schema)) and reject
incompatible records without changing stored state or contacting a provider.
A retained sibling lock covers the whole transaction, including validation,
waiting, and remote effects. Readers can retain a complete opened version
during atomic replacement. Temporary contention receives bounded,
contention-specific retries; semantic conflicts and unrelated I/O failures
remain explicit.

The utility records intent before claim creation/deletion and outcome after
the service reply. Claim activation and completion use the same intent
discipline. An interrupted or ambiguous write is not replayable.
Unknown service evidence never becomes an empty successful result. Credentials
do not enter journals or diagnostics. Authentication and permission errors
remain visible to the calling skill and its human decision gates.

## Installation and platforms

Windows and Linux use the same commands and records, with native paths and
UTF-8 content. Windows and WSL have separate native installations and
authentication. The binary uses mimalloc on both platforms.

`Install.ps1` installs from the local package with Cargo and `--locked`,
using the repository toolchain. It verifies invocation through `PATH` before
updating skill links. Cargo owns the installation root and conflict detection.
Re-running setup upgrades unchanged package versions from local source.
There are no skill-specific versions or bundled binaries.
Local installations optimize for the installing machine's CPU rather than
producing binaries intended for transfer to other machines.
