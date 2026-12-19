# ss-review-proactor implementation

## Boundaries

The primary agent owns configuration, selection-mode resolution, local checkout
preparation, the skill handoff, and human interaction. It may execute the
handoff directly or delegate the whole `ss-review` invocation only after
establishing that the destination can dispatch and track all required
background runtime task workers through the installed `ss-review-prep`,
`ss-review-prep-nested`, `ss-review-worker`, and `ss-review-writeup` custom
agent profiles and required model, reasoning-effort, context-tier, and mode
settings. This includes independent finding writeup tasks and Phase 1
hand-back leaves, but not advance proof of child-native nested-task support.
The delegate checks its own tool contracts; each child with optional nested
dispatch checks that capability at its own leaf gate. Focus-area work remains
bounded runtime subagents rather than app project sessions. If the destination
lacks the orchestrator task capability, the primary agent keeps orchestration
when capable or pauses the cycle. The shared `ss-ai` executable owns repository
enumeration, eligibility, ordering, claim writes, the waiting period, and
revalidation.
It emits one JSON result and keeps a local journal in session state.

A delegated review returns a complete file-backed user-gate handoff rather
than question text alone. The delegate calls
`ss-ai workflow prepare-proactor-prompt`, which binds the cycle, decision,
active handoff, and presentation digests while registering one pending
decision. The prompt schema binds only the cycle, decision, stage, handoff,
and presentation identities. The primary agent checks active reservation
ownership, presents the immutable Markdown file containing the finding or
document material, links, pull request reminder, question, and any suggested
options, and calls `ss-ai workflow record-proactor-response`. The command stores
the nonblank UTF-8 answer verbatim. It relays only the returned path and resumes
the same review. Consumers deserialize these `ss-ai`-written envelopes directly
instead of re-validating them.

Loop control belongs to the primary agent, not the selection executable.
The agent repeats stages 1 through 5 by default and runs only one review under
the user's explicit one-shot instruction. It retains the latest instruction in
the materialized handoff's optional path and derives recovery from cycle-bound
state files through `ss-review`, pauses, and compaction. A request to make the
current review the last one disables the
next cycle without interrupting that review or answering its human gates.

The continuation boundary follows the complete `ss-review` workflow, including
learning, or a clean `review abandon` closeout after the active pull request
closes before publication. Selection confirmation, worker completion,
publication alone, and turn completion do not authorize the next cycle. An
empty selection advances to the next repository and ends the invocation only
after the complete list is exhausted; unresolved questions, failures, and
cancellation block continuation.
The agent checks the latest loop instruction before restarting configuration
and does not reload an earlier opt-in over a later stop instruction.

The primary agent resolves the ordered repository scope before calling the
selection executable. One or more explicit invocation or schedule repositories
override the one-entry default from the invocation's Git checkout. The default
comes from session repository metadata or, when absent, the checkout's fetch
remote as specified in the design's repository scope. The agent validates the
complete list, preserves its order, and removes exact duplicate URLs. It converts
clone URLs to browser URLs and passes only the active repository as
`--repository-url` to `review select`; the executable remains a
single-repository operation and validates the provider coordinates. Selection
persists that URL in the journal, and confirmation, pre-publication checks, and
completion infer it from `--state-path` rather than re-accepting it or inferring
scope from a temporary checkout. Later cycles retain the
original invocation directory, validated repository-schedule path, active
position, exhausted
repositories, and resolved per-repository configuration unless the user changes
them, including after learning uses another worktree.

The primary agent resolves Azure tenant configuration without a user prompt.
Explicit per-repository values take precedence over a shared explicit value.
Otherwise, the agent reads the active tenant from `az account show` and omits
the optional `--tenant` argument when discovery produces no usable value.
Selection persists the resolved tenant (or absence of one) in the journal for
confirmation, check, and completion, and the same value or absence reaches the
review handoff.
Native authentication failures remain the authority when the authenticated
Azure CLI account cannot access the selected organization.

The same invocation-level selection mode is passed to `review select` for every
candidate and repository and persisted in the cycle's selection journal.
Confirmation and any replacement candidate use the persisted mode from
`--state-path`.

The active repository remains selected across completed reviews. A
`noCandidate` selection or confirmation marks it exhausted and advances the
cursor. The agent creates and confirms a fresh cycle for the next repository;
it never revisits an exhausted repository during the same invocation. A failure
or unanswered user gate does not advance the cursor. One-shot mode still checks
later repositories when necessary to find the first candidate, then stops after
that review completes.

For each cycle, the primary agent creates a fresh subdirectory in session state
containing the selection journal and a separate review-state directory.
The handoff supplies the review-state directory as the root for all `ss-review`
artifacts and worker outputs. Fixed artifact filenames therefore remain local
to one review, including decision logs and publication records. The selection
executable's journal schema and lifecycle remain unchanged: a new cycle uses a
fresh journal, while confirmation reuses its own cycle's journal.

The primary agent's checkpoint contains one active-cycle identity with the
pull request URL and number, repository URL, cycle directory, selection
journal, review-state directory, checkout directory, and current stage. Every
resumed or newly dispatched action must derive all of its pull request and
artifact paths from that record. Stages 1 through 3 progressively construct
the record as a pending identity: configuration establishes the repository
and fresh paths, selection supplies the pull request, and confirmation supplies
the checkout and established active state. Those stages can create the record
when no previous active cycle remains; stage 4 and later require an existing
matching identity. The agent never mixes two cycle roots in a command, worker
batch, or turn. Stage 4 materializes `proactor-handoff.json` natively and passes only that
path plus bounded identifiers to the delegated review.

Before final review publication, a resumed cycle runs the read-only
`review check` command and first requires its `target.webUrl` to match the
active pull request. That check enforces target availability and active-claim ownership.
It does not reapply candidate eligibility, including reviewer state
or commit recency. Before phase 8, when a matching `review check` returns
`targetClosed` (without explicit user authorization for closed-PR publication),
the proactor hands the confirmed cycle to stage 5 to run `review abandon` once
(deleting the owned active claim comment if present and marking the cycle
`abandoned` and immutable), then continues to the next eligible pull request
instead of pausing. During phase 8, resumption preserves any recorded closed-PR
publication authorization and resumes the phase-8 destination choice or
publication recovery rather than auto-abandoning an audited review. After phase 8 completes, phase 9 validates the
exact cycle's journal
and durable phase-8 completion record instead of repeating the pre-publication
check. For a review with nothing to publish, the maintained checkpoint entry that binds the cycle
identity, final source commit, destination, outcome, and
reason is that durable record. After successful tracker publication, a checkpoint entry binds the
tracker result, cycle identity, and final checked
source commit for the same purpose. A failed or ambiguous phase-8 outcome
remains in publication recovery and cannot enter phase 9. The stage-5 `review complete`
command then validates the active claim and ownership without
candidate eligibility. Completed cycles become immutable history before
selection begins again, so a familiar fixed filename or a late worker result
cannot make an earlier cycle active.

The stage-5 aggregate remains in primary-session prose and must not become
shared `ss-review` publication data. Before an `ss-review` GitHub summary is
published, filter proactor diagnostics to the selected pull request's exact
repository. Do not include other repository URLs, identities, candidates,
claims, journal paths, exhaustion state, or ordered-list position.

Confirmation journals the activation intent before updating the remote marker
from reserved to active. The review invokes the read-only `review check`
operation immediately before publication. After phase 9, the proactor journals
the completion intent and changes the marker to completed. Interruption in an
activation or completion update requires human reconciliation.

The primary agent creates a unique `c-` plus 16-lowercase-hex temporary
checkout subdirectory per cycle under an external checkout parent. It resolves
the default with `SS_AI_WORKTREE_ROOT`, `<LOCALAPPDATA>\ss-ai\wt`,
`<XDG_DATA_HOME>/ss-ai/wt`, or `<HOME>/.local/share/ss-ai/wt` according to the
same platform convention as managed worktrees. A user-supplied parent follows
the same canonical boundary check: the parent must neither equal nor reside
inside session state. It passes the checkout's absolute path to `ss-review` and
keeps it available through user-input pauses. Checkout placement does not
change the journal's session-state location. Keeping the clone outside session
state also keeps any Git administrative worktree registration cleanup outside
that directory.

Both skills call the same installed `ss-ai` executable (resolved from `PATH`
first, then Cargo's standard bin directory); neither imports another skill's
private libraries. The proactor still requires `ss-review` for its handoff.
Shared native transports
provide GitHub CLI execution, Azure OAuth acquisition, UTF-8 REST, structured
errors, and bounded read retries. Claim creation and deletion disable retries.
Azure DevOps comment deletion explicitly permits an empty successful response.

The primary agent applies `../ss-review/error-recovery.md` to command failures.
It corrects invocation and checkout mistakes and uses bounded retries for safe
transient operations. Restarting selection or confirmation requires evidence
that no remote write was attempted and that the journal lifecycle permits
re-entry; a transient read failure inside either command is not sufficient.
Intermediate claim states remain subject to human reconciliation. Recovery
does not erase journals, choose another PR to bypass a failed review, cancel
independent preparation workers, or answer human gates. Permission denials and
other unrecoverable external failures still stop the affected workflow.
A skipped, dismissed, cancelled, timed-out, or unrecognized user-input result
is an unanswered gate. The agent stops the current workflow before any
dependent state transition rather than interpreting the result.

## Platform reads

GitHub lists open pull requests through paginated REST and reads their commits
through the GraphQL commits connection. The REST pull-request commits endpoint
is not used because it caps the result at 250 commits. Requested reviewers,
submitted reviews, and issue comments are paginated independently. Selection
ignores pending and dismissed submissions when deriving reviewer assignments.

Azure DevOps lists active pull requests with `$top` and `$skip`, continuing
until an empty page so a service-side page-size limit cannot truncate selection.
Commit lists use the service continuation token. The shared transport exposes
that token only to callers explicitly requesting a page envelope; ordinary
capture calls still reject unexpected continuation. Repeated pages or tokens
are errors rather than infinite loops. Thread lists include resolved threads
and ignore deleted threads and comments.

Adapters reduce these payloads to target coordinates, assignment and submitted
review participation, eligibility, the newest non-future committer timestamp,
and discussion comments. Completed markers authored by the authenticated
reviewer exclude a candidate for 48 hours after their last content update, even
when source or participation evidence made the completed review historical.
A marker that still matches both evidence values excludes the candidate after
that window. Selection and confirmation apply the same exclusion before
admitting the candidate. Identity comparison
uses the shared utility's platform identity rules rather than display names.

Azure DevOps eligibility excludes declined reviewers
for both selection and confirmation. The native reader filters `hasDeclined`
before reducing entries to assignment evidence. A nonzero vote supplies
submitted-review evidence only for an active assignment. Registration still
includes declined entries so ordinary `ss-review` registration preserves
existing reviewer state.

## Claim lifecycle

The claim marker is a versioned HTML comment:

```text
<!-- ss-review-proactor:v3 session=SESSION_TOKEN claim=CLAIM_UUID state=STATE revision=SOURCE_COMMIT review=PARTICIPATION_FINGERPRINT -->
```

The session token comes from the primary session. A fresh UUID distinguishes
each attempt, including attempts within the same session. Expiration is derived
from the service timestamp, not a timestamp claimed by the comment body.

The primary agent supplies the claim announcement through `--claim-message`,
applying the current user's communication policy. The helper preserves that
text and appends the protocol marker; it supplies no attribution of its own.

The journal records the session, repository, selection mode, authenticated
identity, attempted pull request numbers, claim token and remote identifiers, and outcome
diagnostics. It is written before claim creation, then after the remote reply,
along with the earliest time the final check may start.
A file left mid-operation is evidence for human reconciliation, not authority
to replay the write.

Journal updates use the shared atomic output writer: serialize to a unique
temporary file beside the journal, then rename it over the destination. The
previous complete record remains available if the temporary write fails.
A retained sibling lock covers the complete selection or confirmation operation,
including its remote effects. Concurrent commands using the same journal wait
through temporary contention, then recheck the committed lifecycle state.
Unrelated I/O errors and persistent contention remain explicit failures.

Ownership checks use the remote comment identifier, author, session token, and
claim token. Surrounding prose and line-ending normalization do not affect
ownership. The original body remains in the journal for diagnostics.
The final check requires the live claim recorded by this cycle's journal,
not any comment sharing its author or session identifier. Expired reserved
claims from earlier attempts are ignored. Active claims never expire based on
their creation time, and completed markers are evidence rather than live
reservations.

Selection returns `claimed` immediately after posting, without waiting or
checking the claim. The agent uses the interval to prepare the local PR
checkout and complete any user interaction, then runs confirmation.
Confirmation waits only until the recorded earliest check time, if necessary,
and performs the sole post-claim check. It returns `confirmed` while the same
claim is uniquely live and the PR remains eligible. Otherwise it deletes the
owned comment if present and claims another candidate, excluding all attempted
candidates. Each replacement gets its own preparation interval and final check.

The journal is not a distributed lock; remote discussion is authoritative.
Reserved claims are not renewed while waiting for a person. Confirmation
changes a valid reserved claim to active before handoff. The publication
check verifies active ownership, and completion changes the marker only after
the review finishes. A completed claim remains in the discussion as diagnostics.

## Verification

Instruction contract tests cover default looping, explicit one-shot control,
the latest-user-instruction boundary, completion-only continuation,
same-repository continuation, ordered `noCandidate` advancement,
all-repositories-empty termination, skipped-question suspension, active-cycle
resume validation, and per-cycle state isolation across the proactor and review
handoff. Recovery
contracts cover corrected invocations, bounded transient retries, preserved
human gates, and reconciliation before replaying ambiguous external writes.

The clock and waiting operation are injected. Offline tests advance a fake
clock and mutate fake discussion state during the wait, never sleeping or
waiting for a real-time timeout. Platform tests cover actual request shapes,
paging, timestamp selection, identity comparisons, and claim cleanup.

Cargo integration tests run the real mimalloc-backed executable from outside
the skill directory, using test-owned provider launchers and HTTP servers.
They cover platform identity dispatch, Azure tenant forwarding, selection,
confirmation, retained file locks, atomic replacement, and the single-JSON-output
contract without live service access. Isolated Cargo installation tests verify
PATH discovery and same-version local-source upgrades on Windows and Linux.
