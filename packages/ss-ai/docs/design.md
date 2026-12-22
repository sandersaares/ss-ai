# Skills utility design

## Purpose and boundaries

`ss-ai` supplies operations shared by the repository's skills through
one native executable (discovered on `PATH` first, with fallback to Cargo's
standard bin directory for non-login or non-interactive shells). It owns deterministic decisions and complete
service/file transactions. Agents own repository selection, checkout preparation,
review judgments, and human interaction.

## Outcome integrity and minimal state

Native code enforces outcome invariants: immutable source authority and Git
comparisons, isolated source checkouts, provider freshness and uncertain-write
reconciliation, human authority gates, final domain coverage, and bounded
transport. It does not prove that an LLM read a passage, considered an option,
or followed an intermediate reasoning step.

Workers read immutable inputs and write local, non-overlapping drafts. A
coordinator publishes one sealed aggregate from completed drafts. Shared human
decision journals and provider transactions retain their locks, freshness
checks, reconciliation, and publication receipts. Source-rewriting provenance,
per-character reading receipts, mandatory negative-decision logs, shared
runtime dispatch ledgers, and multi-round LLM self-verification records do not
carry outcome authority and do not enter persisted state.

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
Pinned source preparation probes commit and blob availability locally with
`git --no-lazy-fetch`. It verifies the head and any caller-supplied base commit
before exposing source authority. When the origin is a partial clone and the
caller supplies a base commit, preparation obtains only missing blobs in the
base-to-head range through authenticated Git. Existing-state reviews omit the
base commit because worktree checkout already materializes the reviewed tree.
Complete local object sets require no network access; preparation fails when
any required object remains unavailable.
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

Phase 5 prepares one immutable pass from the verified consolidated finding
set. The pass manifest binds the source root, pinned commit, source generation,
active inputs, upstream artifacts, and every shard to exact bytes. Each shard
has an immutable `inputs/<shard-id>.json` and a private output directory.
Workers write `outputs/<shard-id>/attempt-<n>.json`; exclusive attempt paths
prevent retries from overwriting one another.

`ClassificationStatus` reports valid, missing, and invalid attempts. A write-once
`pass-commit.json` makes the first completed aggregate authoritative, and later
resumes ignore late worker files. Every commit acquires the
`audit-decisions.json` transaction, rechecks the verified source and active
pass, and refuses to replace a conflicting human verdict. Intervening human
judgments remain authoritative.
## File-backed workflow inputs

Workflow coordinators keep worker prompts bounded by materializing immutable
files in session state and passing only absolute paths and scalar selectors.
Each local worker phase creates a manifest directory containing a versioned
`manifest.json`, immutable `inputs/<item-id>.json` files, and private
`outputs/<item-id>/` directories. A worker writes exactly one
`attempt-<n>.json`; overlapping launches use different ordinals and cannot
replace an earlier accepted result.

Phase 2B supplies each reviewer an authoritative structured `reviewerInput`
at `INPUT_PATH`. Its assigned group identities, selected file collections, and
precursor exclusions stay in that file rather than being substituted into the
dispatch prompt.

Phase 2A publishes `sealed-decisions.json`, Phase 2B publishes
`review-detection.json` and `writeup-manifest.json`, Phase 2C publishes
`findings-index.json`, and Phase 5 publishes `pass-commit.json`. Each aggregate
uses coordinator-owned write-once publication. Status scans attempt files for
valid, missing, and invalid items. When an aggregate exists, resume reads that
aggregate as authority and ignores late output.

The manifest binds `SOURCE_ROOT`, `PINNED_COMMIT`, `SOURCE_GENERATION`, and the
upstream sealed artifact digest. Worker assignments carry `SKILL_ROOT`, the
absolute executable, the manifest identity, and the private output directory.
They do not consume shared queue claims or runtime dispatch ledgers.

Shared human decision journals and provider transactions retain locks,
freshness checks, uncertain-write reconciliation, and verified publication
receipts. Local worker analysis keeps single-writer private attempts; it does
not share those transaction records.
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
Report and comparison completion remain blocked by `pathPredictedJudgment` and
`templatedJudgment`. `counterexampleReviewSample` is a non-blocking diagnostic;
reporting does not require a separate semantic-attestation file. Worker
assignments retain explicit evidence-only or semantic-classification authority.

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
Selecting enough context remains the assessor's responsibility; native
evidence preparation fails closed when a required bundle cannot be produced
and keeps incomplete examination distinct from substantive uncertainty.
Model-visible discussion retains descriptions, review and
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
immutable bounded evidence bundle.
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
Focus-area batches use immutable inputs and private per-attempt verdict files.
The coordinator aggregates completed verdicts in deterministic queue order and
short-circuits that prefix as soon as significance is established.
Transport fragments do not require semantic notes. Workers group changes with
shared substantive conclusions using native-issued snapshot-bound short references.
Native code derives exact per-change coverage, evidence bindings, and replacement
bookkeeping. Workers provide one final synthesis of independently reasoned combined
effects, material discussion and its disposition, and unresolved concerns.
Native code validates and completes that synthesis atomically on direct paths,
or retains it pending bounded, parallel user-scoped focus-area batches when
applicable guidance is bound (see [automatic reapproval](reapproval.md#evidence-and-publication)).
Each batch owns at most four areas and a `48 KiB` combined-document cap; up to
sixteen attempts may be live. A focus area larger than the cap fails
preparation rather than becoming an uncapped singleton. The immutable plan
persists each area's measured byte size; preparation and assigned reads still
verify exact bytes. The native coordinator accepts results in deterministic queue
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
verbatim focus-area guidance before reviewer dispatch. The precursor matrix
records an explicit decision for every focus area and file group. A complete
matrix seals into one immutable handoff.

Phase 1 snapshots instruction files exactly once and indexes their true YAML
frontmatter, preamble, heading tree, byte ranges, and line ranges. Each section
retains an independent parent chain. Native indexing resolves relative links
from the referring document directory, retrieves each canonical target once,
and separates document retrieval from fragment selection. A fragment marks only
the selected heading subtree as reachable; unrelated sibling chapters do not
enter coverage.

One directly dispatched `ss-review-prep` worker classifies normative links,
records unresolved normative prose imports, groups reachable sections, and
lists excluded operational sections. The worker never rewrites normative text
and never emits line-interval provenance. `PublishFocusAreas` validates the
single `focus-area-groups.json` record, resolves full multi-path inheritance
chains, renders exact source bytes, and publishes a `catalog.json`. The command
accounts for every direct or normatively reachable section exactly once.

Every section carries an applicability alternative for the direct context and
for each complete normative import chain. A section-wide override cannot
narrow inherited alternatives. A path-specific override names one complete
alternative chain. The native catalog keeps a conservative
`necessaryPathScope` and uncertainties for every alternative. A focus area is
excluded by changed paths only when every section and alternative has a valid
scope, has no uncertainty, and no changed path matches any alternative.

Publication is complete only when every normative link resolves, every
normative fragment matches, unresolved normative imports is empty, and no
candidate traversal was truncated. `ss-review` accepts a degraded publication
with a warning. `ss-autoreapprove` requires a complete publication and a
user-instructions-only snapshot.

The generation record keeps `sessionState` bound to the canonical review root.
Its `preparationState` names the private `fa/g-...` generation directory, and
native commands continue to accept the review root as `--session-state`. The
consolidated `pwsh-calls/prepare-focus-areas.md` recipe orchestrates the
generation handoff and directs direct artifact access through
`preparationState`.

Discovery cache lookup uses the immutable source snapshot, mode, and grouping
schema. The immutable publication identity separately binds the index, resolved
reference bytes, grouping record, catalog, and rendered focus files. A degraded
publication never serves as a complete cache hit for `ss-autoreapprove`.

Review work schema version 5 consumes that sealed handoff without evaluating
filesystem globs. It retains selected groups for review and materializes
excluded groups as completed file assessments with the filter reason. A focus
area with no selected groups produces one complete empty reviewer shard. An
entirely pruned review remains a valid manifest and continues through delivery
with no findings; it does not depend on a shared runtime queue.

Filter and focus-area phases publish immutable, manifest-scoped inputs and
private attempts directly. Sliding-window batch preparation reserves
deterministic attempts atomically and skips items with open assignments by
default. Coordinators explicitly use `--include-open-assignments` only to
recover abandoned workers; the file state cannot prove worker liveness.
`prepare-writeup-assignments` reserves retries only, while initial writeup
dispatch uses `prepare-writeup-workers`. Status inspects every durable attempt
without discarding validation failures and reports whether all items have a
valid attempt. Aggregation accepts only complete phase readiness and uses
bounded result delivery. These commands do not advance or claim a shared
queue. Native commands preserve the review-work schema-version-5 handoff, and
manifest-level writeup discovery remains read-only and requires whole-manifest
Phase 2B detection signoff.

Worker assignments use schema version 6. Their dispatch prompt is an opaque
bootstrap that coordinators forward verbatim; it does not expose document
descriptors or paths for rewriting. The materialized prompt document carries
the full recovery, native file I/O, and spill-reading policy. The native reader
publishes a complete document manifest and live observational status for review
checkpoints and writeup staging files. A status snapshot reports access and
JSON validity without claiming ownership of the path. Every incomplete
`worker-document` or `read-spill` page emits an executable-ready `nextCommand`
that advances to the next cursor, including the full assignment path where
required. Spill descriptors use a concrete path in `readCommand`, and page
sizing accounts for continuation data so execution always makes forward
progress within the bounded output envelope.

Structured reviewer input remains outside the shared-document reader:
`worker-document` carries shared Markdown only, while the assignment's
`inputPath` names the validated versioned JSON input read directly by the
reviewer. Review, filter, writeup, and adjudication preparation use an explicit
PR capture first and otherwise discover `session_state/pr-context.json` when it
exists. Focus-area assignments never auto-bind that capture. Phase 5 uses the
active classification shard's exact scope and context, including an absent
context, rather than inheriting initial review authority.

Manifest-backed worker preparation inherits the manifest scope and authorization
values when callers omit those options. A supplied scope must identify the same
file, and a presence-only authorization switch confirms only a `true` manifest
value. Conflicting explicit values fail before assignment publication. This
rule also keeps refreshed captures bound to any historical PR identity retained
by the manifest.

Phase 2C writeup assignments bind one reconciled `(reviewerId, writeupId)` to a
deterministic staging path. Normal dispatch prepares pending items in a bounded
batch; the explicit-pair command exists only for selected retries. Phase 3
adjudication assignments bind a complete
authorized cluster set and scalar connected-component metadata, then resolve
every union finding ID to its reviewer artifact before a worker starts.
Bounded components use one grouped assignment. Oversized multi-cluster
components use bounded per-cluster assignments with one `componentId`.
Workers publish their merge-only draft to `outcome.json`; they do not mutate
the shared merge plan.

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

Phase 2B reviewer output is the schema-version-1 `reviewerAttempt` envelope.
It requires `schemaVersion`, `reviewerId`, `excludedFiles`, and `assessments`;
an explicit empty assessment list is valid. Native aggregation
validates each reviewer shard, preserves the immutable review-filter decisions,
and publishes `review-detection.json` plus one `writeup-manifest.json` item for
each candidate issue.

Phase 2C writeup workers emit one formatted finding in a private attempt file.
Native aggregation validates every finding and publishes `findings-index.json`.
Reviewer finding artifacts use schema version 4 and contain the validated
findings and removal history only; they do not contain writeup receipts or a
second replay log. Finding validation continues to enforce anchors, impacted
paths, follow-up destinations, titles, and provenance.

Phase 3 reads the write-once Phase 2C index and computes connected components
from candidate clusters. Components remain grouped when they fit the worker cap;
oversized components split into bounded units. Every unit writes a private
merge-only draft to `outcome.json`. The schema-version-3 aggregate contains only positive
merges, so it never stores mandatory negative decisions.

An explicit `{ "merges": [] }` keeps every finding in the assigned unit
separate and carries all of them forward. An absent, corrupt, or invalid unit
output blocks consolidation. Aggregation reports the exact source finding IDs
claimed by overlapping merge units and writes no consolidated result until the
conflict is resolved. Merge destination validation uses the same new-comment
or existing thread-and-comment boundary as final publication. Every unmerged
finding carries over unchanged.

Review status is observational: it never claims work, advances a queue,
publishes decisions, or repairs worker artifacts.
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
batch's comments and submission have been verified. Each GitHub review contains
at most 20 comments. Mutations use a two-second base pace that adaptively
doubles to at most 30 seconds after throttling. Batches pause for 60 seconds, or
120 seconds after throttling. Explicit GraphQL rate-limit refusals, including
secondary throttles, slow and retry in process.

Submission uses GraphQL and bounded read-only state polling. Before submission,
GitHub treats pending reviews owned by the authenticated account as
disposable. An ambiguous or transient staging failure may discard those drafts
and rebuild a batch at most twice after the initial attempt. The publisher
performs no separate pre-submit finding verification. Once submission begins,
the current run does not discard the draft. An uncertain accepted submit is
never sent a second time merely because its final readback failed.

An ordinary re-run automatically recovers compatible nonterminal GitHub
publication journals. A batch is submitted, possibly submitted, or unsubmitted.
Submitted batches are verified and skipped. A possibly submitted batch is
polled: a confirmed submitted state becomes submitted and is verified, while a
confirmed pending state becomes unsubmitted and is rebuilt. An unknown state
fails closed. Unsubmitted batches are cleanly rebuilt after deletion of
authenticated pending drafts. Recovery binds the exact publication intent and
filters only proven self-owned reviews, threads, and comments from the live
evidence comparison. The prior schema-v5 journal is archived only after
preflight, intent, and freshness checks pass. Draft discard details are not
journal state.

Schema-version compatibility remains strict. Different intent may continue
only when every prior GitHub batch is unsubmitted and all follow-up operations
are pending. A prior submission or possible submission with different intent,
contradictory live state, and every terminal result requires manual
reconciliation. Azure DevOps also fails closed after any attempted remote
write because its comments and votes publish immediately without a disposable
draft boundary. Azure DevOps can start fresh after a compatible pre-write
failure. Recovery restores only proven self-reopen state when the journaled
reply is otherwise the sole change. Thread follow-up runs after every batch
succeeds and allows other owned replies before refusing a reopen when later
human interaction appears.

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
