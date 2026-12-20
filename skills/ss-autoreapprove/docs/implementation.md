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
schema version 5 `focus-area-source-identity.json` activates it.

When the snapshot reports `externalFileCount == 0`, automatic reapproval accepts
a verified empty user focus-area set without cache restore or generation.
Otherwise it restores from the external cache under
`~/.copilot/cache/ss-review/focus-areas/v1` and validates a hit before use. A
durably confirmed miss authorizes a Stage 2 generation.

Generated work uses one `fa/g-<8-hex>/` directory. Generated publication uses
`fa/p-<8-hex>/`; restored publication uses `fa/c-<8-hex>/`. Schema version 5
`focus-area-generation.json` commits the authoritative revision last. Source,
generation, publication, and restore directories remain write-once. Incomplete
directories stay inert, and automatic reapproval never renames or deletes a
directory inside session state.

Stage 1 owns the session operation lock while it commits snapshot and restore
transitions. Indexing, grouping publication, and cache storage retain that
authority as their transaction boundary. The coordinator dispatches one direct
grouping worker; no generation-local map, assembly, or scope-verification lock
exists.

After core synthesis pauses, the schema-version-26 PR run owns an immutable
focus-area batch plan. Native preparation sorts applicable areas into deterministic
contiguous batches of at most four areas, limited to `48 KiB` of combined
document bytes. Preparation fails if one focus-area document exceeds the cap.
At most sixteen batches run concurrently.

`advance-focus-areas` writes
`fa-batches/<snapshot>/batch-<NNN>-attempt-<MMM>.json` once and then commits the
assignment independently of the run journal. Each worker writes its verdict to
its private `<attempt>-verdict.json` path. A pre-commit assignment is inert;
re-emission is idempotent. The coordinator reads completed private verdicts in
queue order and never maintains a shared runtime attempt ledger. The assignment
also binds `selfRequestCount` and `selfRequestsDigest`.

Assessment preparation writes
`self-requests/<snapshot>.json` once after native provider and fixing-commit
chronology extraction, then commits the assessment evidence and dispatch
authority last. The schema-version-2 document includes all eligible GitHub and
Azure DevOps comment surfaces plus fail-closed exclusions. Its `commitTimestamps`
bind verified times to commits, `changeCommits` bind canonical inventory changes
to relevant commits, and each request's `eligibleCommits` select commits introduced
after the request. Every exemption binds an exact `fixingCommit`. Focus-area worker
artifacts contain only their immutable assignment and private verdict; no request or exemption
enters the shared focus-area cache.

Workers share one captured PR diff read across the focus areas in a batch.
Native code derives each persisted verdict's snapshot and focus-area digests
from the active assessment and bound assignment after accepting the worker's
digest-free semantic input. Native code accepts only completed batches at the
earliest queue position. A significant verdict completes the accepted prefix
immediately, and the coordinator stops consuming later private outputs.

Assessment time starts with the base work allowance and adds ninety seconds for
each bound batch, capped at twenty-four minutes before the separate publication
reserve. `PhaseTimings` serializes wall-clock transaction intervals under the
file journal while accumulating potentially overlapping preparation, evidence,
reservation, and verdict operation durations independently.
