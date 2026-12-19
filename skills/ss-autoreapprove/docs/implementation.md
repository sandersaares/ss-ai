# Automatic reapproval implementation

The primary agent resolves the complete ordered repository scope and calls
`ss-ai workflow prepare-repository-schedule` before remote repository work.
The native command validates supported repository URLs, tenant associations,
dry-run mode, and the policy file, then atomically publishes the schedule and a
digest-bound receipt. Consumers deserialize this `ss-ai`-written deterministic
record directly.

Automatic reapproval creates one temporary focus-area session when an inspected
pull request requires assessment. Stage 1 writes user-scoped instructions into
one immutable `is/<8-hex>/` revision. The schema version 2
`instruction-source-snapshot.json` record describes that complete revision, and
schema version 4 `focus-area-source-identity.json` activates it.

When the snapshot reports `externalFileCount == 0`, automatic reapproval accepts
a verified empty user focus-area set without cache restore or generation.
Otherwise it restores from the external cache under
`~/.copilot/cache/ss-review/focus-areas/v1` and validates a hit before use. A
durably confirmed miss authorizes a Stage 2 generation.

Generated work uses one `fa/g-<8-hex>/` directory and writes immutable assemblies
under `a-<8-hex>/`. Generated publication uses `fa/p-<8-hex>/`; restored
publication uses `fa/c-<8-hex>/`. Schema version 4
`focus-area-generation.json` commits the authoritative revision last. All source,
generation, assembly, publication, and restore directories are write-once.
Incomplete directories remain inert, and automatic reapproval never renames or
deletes a directory inside session state.

Stage 1 owns the session operation lock while it commits snapshot and restore
transitions. Generation operations retain that parent authority before entering
the generation-local operation, artifact, map, and scope-verification locks.
This hierarchy prevents a generation-local operation from acquiring a
parent-session lock out of order.

After core synthesis pauses, the PR run owns a schema-version-23 focus-area
dispatch ledger. Native preparation sorts applicable areas into deterministic
contiguous batches of at most four areas, limited to `48 KiB` of combined
document bytes; one oversized area remains a single-area batch. Each batch has
monotonic attempts and at most sixteen live attempts can own capacity across the
run.

`advance-focus-areas` writes
`fa-batches/<snapshot>/batch-<NNN>-attempt-<MMM>.json` once and then commits the
ledger reference last. A pre-commit file is an inert orphan. Re-emitting an
unacknowledged `Dispatching` attempt is idempotent; reconciliation retires
failed or abandoned ownership and the next reservation skips orphan revisions.
The assignment also binds `selfRequestCount` and `selfRequestsDigest`.
`read-self-authored-requests` journals core delivery or character ranges bound
to the complete `(snapshotDigest, assignmentDigest, batchId, attemptId)` tuple
before a refusal or exemption-bearing verdict can enter the queue.

Assessment preparation writes
`self-requests/<snapshot>.json` once after native provider and fixing-commit
chronology extraction, then commits the assessment evidence and dispatch
authority last. The schema-version-2 document includes all eligible GitHub and
Azure DevOps comment surfaces plus fail-closed exclusions. Its `commitTimestamps`
bind verified times to commits, `changeCommits` bind canonical inventory changes
to relevant commits, and each request's `eligibleCommits` select commits introduced
after the request. Every exemption binds an exact `fixingCommit`. Focus-area worker
artifacts retain request receipts only in the per-PR run; no request or exemption
enters the shared focus-area cache.

Workers share one captured PR diff read across the focus areas in a batch.
Native code derives each persisted verdict's snapshot and focus-area digests
from the active assessment and bound assignment after accepting the worker's
digest-free semantic input. Native code accepts only completed batches at the
earliest queue position. A
significant verdict completes the accepted prefix immediately and changes later
pending, staged, or live batches to `ShortCircuited`.

Assessment time starts with the base work allowance and adds ninety seconds for
each bound batch, capped at twenty-four minutes before the separate publication
reserve. `PhaseTimings` serializes wall-clock transaction intervals under the
file journal while accumulating potentially overlapping preparation, evidence,
reservation, and verdict operation durations independently.
