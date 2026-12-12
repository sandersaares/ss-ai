# Review workflow error recovery

This policy applies to `ss-review`, bounded workers, and `ss-review-proactor`. A
failed command blocks dependent work, but does not itself trigger blind retry or
prove completion, empty work, or approval.

Internal work uses only the runtime task tool. A missing task primitive or exact
spawn setting stops the worker at one `NESTED_TASK_DISPATCH_REQUIRED` hand-back;
the hand-back preserves the complete prompt, inputs, outputs, state paths,
settings, mode, synchronous continuation, and reason. Do not substitute
`create_session`, app project/chat sessions, session messaging, inline child
work, or weaker settings. Only a whole-review handoff may select an app child,
and that authority does not transfer to bounded workers. If capability changes
after work starts, reconcile active or uncertain tasks and use the existing
phase-2 assignment/resume path before transferring or replacing work.

# Stage 1: diagnose and preserve

Check exit status and diagnostics before using output. Retain the failed command,
absolute paths, phase, journal, receipt, and cycle identity.

| Failure | Recovery |
| --- | --- |
| Orchestration mistake: bad path, argument, quoting, or draft | Correct the exact cause from the recipe and retained artifacts, then retry the affected operation. A missing output is not permission to invent a prerequisite. Resume its producer or repair the draft through maintained writers and validators. |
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

For final GitHub publication, `--resume-discarded-publication` is allowed only
when the journal proves successful deletion of the pending draft, no in-flight
or submitted-review readback, no attempted reply, and no successful or
ambiguous completion. The command archives the exact journal. Ambiguous submit
and reopen responses use the command's read-only reconciliation and acceptance
rules; if reconciliation fails, preserve the human-reconciliation requirement
and never resubmit. Never replay success to repair later cleanup failure.

# Stage 3: resume the affected work

Verify required output and continue from the failed step, not from review start.
Keep unrelated preparation and review workers running unless their inputs are
invalid or stopping them is required for safe repair. A bounded worker reports
the diagnostic, corrections, paths, and unresolved work without asking the user
or cancelling other work. The orchestrator applies the same policy before
escalating.

Recovery cannot supply audit decisions, merge approval, installation consent,
or publication adjudication. Preserve supported best-effort outcomes instead of
turning an overview-publication or rendering fallback into false failure.

# Stage 4: recover precursor filter state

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