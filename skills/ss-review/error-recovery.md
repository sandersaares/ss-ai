# Review workflow error recovery

This policy applies to `ss-review`, bounded workers, and `ss-review-proactor`. A
failed command blocks dependent work, but does not itself trigger blind retry or
prove completion, empty work, or approval.

# Stage 1: diagnose and preserve

Check exit status and diagnostics before using output. Retain the failed command,
absolute paths, phase, journal, receipt, and cycle identity.

| Failure | Recovery |
| --- | --- |
| Orchestration mistake: bad path, argument, quoting, or draft | Correct the exact cause from the recipe and retained artifacts, then retry the affected operation. A missing output is not permission to invent a prerequisite. A missing or unresolvable skill root, guide, schema, or recipe path is a prerequisite blocker to report to the orchestrator, not permission to search outside the assigned skill root or workspace or through other session snapshots. Resume its producer or repair the draft through maintained writers and validators. |
| Safe transient failure: throttling, connection, service, or lock contention | Use command-specific retry guidance first. Without one, allow at most three total attempts. Honor waits for known contention; worker replacement does not reset the budget. |
| Unrecoverable external failure such as permission denial | Stop the affected workflow and report the diagnostic and required action. Never change identity, bypass permission, or install tooling without consent. |
| Ambiguous write or required human decision | Apply Stage 2. Preserve state and pause until reconciliation or a real user's answer exists. |

# Stage 2: prove that retry is safe

Retry corrected local reads and PR-context queries. For context errors, keep all
access inside [`pwsh-calls/query-pr-context.md`](pwsh-calls/query-pr-context.md); never read the raw capture,
fetch alternate provider data, or accumulate pages unboundedly. Resume its saved
reader or restart only under the documented cursor rules.

Local writes must follow their idempotent retry or resume procedure and preserve
findings, classifications, feedback, coverage, and receipts. Before retrying
any external-write-capable command, prove from diagnostics and durable state
that no write was attempted. A timeout, lost response, missing receipt, or
read-only substep does not prove that. Replay a corrected pre-write invocation
only when documented re-entry permits it. Honor explicit rate-limit retries,
but never blindly replay reviewer registration, claims, overview publication,
review submission, replies, or tracker creation. Do not delete or move journals
and publication records to enable retry.

For final GitHub publication, a compatible schema-v4
`publication-result.json` can authorize safe continuation. When it records an
ambiguous `startReview` with no review ID and all findings pending, a clean
partial finding prefix with at most one ambiguous or in-flight next finding, an
unsubmitted pending draft with `draftDiscarded: false`, a verification-only
failure after an accepted submit, or a stalled multi-batch publication, invoke
`--resume-pending-publication` with the exact same approved inputs. The native
publisher recomputes `publicationIntentDigest`, verifies the live pull request,
draft, authority, receipts, and completed earlier batches, then reconciles an
ambiguous start or finding before replay. It waits for a cooldown and repeats
the read-only check immediately before replay so a delayed receipt is adopted
without discarding valid draft findings. It archives the prior journal to
`publication-result-recovered-<timestamp>.json` and reports that path as
`recoveryArchivePath`. Do not refuse a user-confirmed pending draft solely
because an earlier submit response was ambiguous.

`--resume-pending-publication` is mutually exclusive with
`--discard-pending-review` and `--resume-discarded-publication`, and it requires
an existing output directory. Use at most two invocations for one stalled batch
without forward progress and at most `K + 2` invocations across a `K`-batch
review. Stop and escalate when either cap is exhausted.

Batch-local `--resume-discarded-publication` applies only when the journal proves
that the affected draft was deleted and no state escaped that draft. It
preserves completed earlier batches and restarts only the discarded batch.
GraphQL submit recovery uses one `REVIEW_STATE` read per delayed-commit poll,
revalidates the staged draft and live authority before submit-only retries on
the same review, keeps ambiguity sticky, and never submits again after an
accepted receipt. Batched `nodes(ids:)` reads verify the thread receipts.
GitHub batches contain at most 20 comments. Mutations wait two seconds by
default; throttling adaptively doubles that delay to at most 30 seconds. A
60-second pause separates batches, or 120 seconds after throttling, and live
authority is revalidated after the pause. Explicit GraphQL rate-limit
refusals, including the secondary throttle message `was submitted too
quickly`, are slowed down and retried automatically. Missing receipts for a
start or finding operation use read-only live reconciliation and a post-wait
recheck before replay. Reopen reconciliation runs only after the final batch
and does not reopen a thread when external comments follow our reply.

For a legacy, incompatible, or genuinely non-resumable journal, including
schema v3, multiple ambiguous finding writes in one batch, contradictory
receipts, or conflicting live state, never edit, move, delete, or replay
`publication-result.json`. Guide the user to inspect and submit or discard the
pending review in the GitHub UI, or to reconcile a review that is already
submitted. Ambiguous state outside a supported native resume path remains a
manual-reconciliation outcome. Never replay success to repair later cleanup
failure.

# Stage 3: resume the affected work

Verify required output and continue from the failed step, not from review start.
Keep unrelated preparation and review workers running unless their inputs are
invalid or stopping them is required for safe repair. A bounded worker reports
the diagnostic, corrections, paths, and unresolved work without asking the user
or cancelling other work. The orchestrator applies the same policy before
escalating.

## User-authorized manual workflow repair

When standard native reconciliation or recovery leaves a local workflow
artifact half-completed, inconsistent, or wedged, the orchestrator diagnoses the
exact state and identifies the affected absolute artifact paths, the evidence
it preserves, and the concrete manual repair required. It asks the user to
authorize that repair before changing workflow state. A bounded worker never
performs this repair on its own; it returns the blocker and retained evidence to
the orchestrator.

Once the user explicitly authorizes the repair, the orchestrator may repair or
reconstruct the affected local workflow artifacts and state with broad latitude
to restore a valid next step. Preserve valid work and review evidence, validate
the repaired state with the maintained readers and writers when available, and
resume from the unblocked step rather than restarting completed work. Do not
fabricate findings or user decisions, bypass human audit or publication gates,
or weaken the immutable boundaries that seal validated review state.

Manual repair must not turn an unknown external outcome into a success. Never
create or alter remote publication receipts to claim a write that may not have
happened, and never replay an ambiguous external write without confirming
through the supported reconciliation path or obtaining the user's explicit
confirmation for the required external action. Preserve the original
publication journal and durable receipts while repairing local state around
them. If an external operation cannot be safely reconciled, report the concrete
manual action required and stop at that boundary.

In non-interactive `self-review` mode, which cannot ask the user, an
unrecoverable stuck state remains a blocker. Report the diagnosis and stop
without silently repairing or mutating the workflow state.

Recovery cannot supply audit decisions, merge approval, installation consent,
or publication adjudication. Preserve supported best-effort outcomes instead of
turning an overview-publication or rendering fallback into false failure.

# Stage 4: recover local worker phases

Run [`pwsh-calls/review-status.md`](pwsh-calls/review-status.md) for the matching `filter`, `detection`,
`writeups`, or `classification` phase. Missing or invalid private attempts are
the only recoverable local failures. Allocate the next ordinal after every
existing `attempt-*.json` filename, including malformed files, and dispatch a
fresh assignment in a distinct assignment directory. For an abandoned worker,
explicit crash recovery may use `--include-open-assignments` with
`prepare-filter-workers`, `prepare-review-workers`, or
`prepare-writeup-workers`; or it may issue an explicit fresh-ordinal retry with
`prepare-writeup-assignments` or `worker-assignment`. Never infer worker
liveness from open assignment directories alone.

A valid attempt completes an item even when peer attempts are malformed. The
coordinator never replaces or deletes an accepted attempt. After every item has
a valid attempt, run [`pwsh-calls/aggregate-review-phase.md`](pwsh-calls/aggregate-review-phase.md). An existing
aggregate is authoritative; later attempts and failed publication candidates
cannot change it.

If Phase 2B aggregation completed `review-detection.json` but
`writeup-manifest.json` is missing, rerun detection aggregation. The coordinator
derives the writeup manifest from persisted detection, including immutable input
paths for each assessment. It never reconstructs the manifest from late reviewer
attempts.

Phase 2C validates each authored finding, its anchor, and every inventoried path
before it publishes a reviewer artifact and `findings-index.json`. A rejected
finding remains a rejected attempt; generate a new attempt with corrected content.
A missing or invalid item blocks aggregation.

Phase 5 validates every shard and all human-decision conflicts under the
exclusive decision-journal transaction before it writes any classification
record. A conflicting human verdict always wins. A partially invalid pass writes
neither decisions nor `pass-commit.json`.

For structured LLM outputs outside the Phase 2/5 attempt directories — Phase 1
`focus-area-groups.json`, Phase 3 adjudicator drafts, and Phase 7 revalidation
decision plans — native validation fails closed without committing partial
state. Repair the invalid artifact or re-dispatch a fresh attempt (re-running
`publish-focus-areas`, `prepare-adjudicator-assignments` + `consolidate-findings`,
or [`pwsh-calls/record-auto-approval-decision.md`](pwsh-calls/record-auto-approval-decision.md))
rather than aborting the review.
