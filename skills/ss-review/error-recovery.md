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
access inside `pwsh-calls/query-pr-context.md`; never read the raw capture,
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
unsubmitted pending draft with `draftDiscarded: false`, verification-only
failure after an accepted submit, or a stalled multi-batch publication, invoke
`--resume-pending-publication` with the exact same approved inputs. The native
publisher recomputes `publicationIntentDigest`, verifies the live pull request,
draft, authority, receipts, and completed earlier batches, archives the prior
journal to `publication-result-recovered-<timestamp>.json`, and reports that
path as `recoveryArchivePath`. Do not refuse a user-confirmed pending draft
solely because an earlier submit response was ambiguous.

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
GitHub batches contain at most 50 findings. Reopen reconciliation runs only
after the final batch and does not reopen a thread when external comments
follow our reply.

For a legacy, incompatible, or non-resumable journal, including schema v3 or
partial finding writes, never edit, move, delete, or replay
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

# Stage 4: recover precursor filter state

For a stalled or mismatched Phase 2A, Phase 2B, or Phase 2C worker pool, run
`pwsh-calls/reconcile-review-status.md` first with the matching
`--phase filter`, `detection`, or `writeups`. Its durable `allComplete`,
`remainingIncompleteIds` or `remainingPendingWriteups`, claim diagnostics, and
reviewer state identify the authoritative work still requiring recovery.
Reconcile each incomplete `attemptName` against live runtime agents before
replacing it; never duplicate an owned attempt.

A claimed filter group is recoverable state. Before replacing its worker,
reconcile the coordinator queue's schema version 2 `claimed` entry, persisted
attempt name, live runtime agent, and any durable decision. An uncertain launch
continues to reserve a slot and must not be replaced or duplicated. After a
reconciliation proves the worker did not start or stopped incomplete, prepare a
fresh `filter` assignment in a new attempt directory for the same manifest and
`groupId`. Native replacement preparation updates the existing `claimed` entry
in place with the new attempt identity. The snapshotted scope, overview, and
authorization flags come from the filter manifest and must not be reconstructed
or changed.

A Phase 2B `review` replacement uses the same work-manifest entry and its
snapshotted `scopePath`; do not substitute the original preparation path when
initialization published a different immutable scope snapshot. Prepare it with
`--resume` in a fresh attempt directory. Native preparation updates the
existing reviewer claim in place and preserves the private queue, journal,
artifact, and completed groups.

`record-worker-failure` sets that shard's journal failure and resets
`detectionStatus` to `open`. Ordinary interruption without a durable failure
must remain incomplete without a failure marker. A targeted coverage repair
on an already-completed shard also reopens detection; after every assessment
and writeup enqueue finishes, re-sign it with
`pwsh-calls/complete-review-detection.md` and repeat the Phase 2B gate.

Phase 2C uses three separate recovery paths:

* An ordinarily interrupted writeup task is reconciled against its prior
  attempt's `finding.json` and receipt, then replaced with a fresh immutable
  v4 assignment and replay-aware behavior.
* A durable writeup failure or command error requires inspection of the exact
  diagnostic and staged JSON. Correct a validation rejection at the same
  path. A replay conflict is reconciled against the existing receipt; do not
  overwrite the staged candidate or mark the detection journal failed unless
  the journal itself is corrupt or incomplete.
* Insufficient evidence is clarified through the original detection reviewer
  or a bounded same-identity replacement. Use `enqueue-writeup --writeup-id`
  while preserving `detectionStatus: "complete"`. If artifact publication
  succeeded before the journal update, reconcile the existing receipt rather
  than allocating another writeup identity.

If the validation gate reports a missing decision, rerun that group with a
replacement assignment. If a decision was persisted but is incorrect or
incomplete, the coordinator may correct it only before sealing by using
`record-filter-decision --replace --group-id` with a complete valid draft.
Confirm whether the original write completed before repair; do not use
replacement mode to bypass a live or uncertain worker write.

`validate-review-filter --seal` is the immutable boundary. Once it succeeds or
`sealed-decisions.json` exists, no decision, queue, snapshot, or catalog repair
is permitted. Recover an unsealed filter by repairing its concrete cause and
rerunning validation. If a sealed handoff is invalid, preserve it and stop;
do not create a second seal or mutate sealed state.