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

For final GitHub publication, rerun the ordinary
`ss-ai review publish-final-review` command with the exact approved inputs. No
recovery switch exists. A compatible schema-v5 `publication-result.json`
authorizes automatic recovery. The native publisher classifies each prior
batch as follows:

| Prior state | Automatic recovery |
| --- | --- |
| Submitted | Read and verify the completed review, record the proven result, and skip resubmission. |
| Possibly submitted | Poll the review state. A non-pending review becomes submitted and is verified. A confirmed pending review becomes unsubmitted. An unknown state fails closed. |
| Unsubmitted | Discard pending reviews authored by the authenticated user, stage the batch again, and submit the clean rebuild. |

The same-intent check and live evidence check happen before the publisher
replaces the journal. Submitted work contributes only verified self-owned
reviews, threads, and comments to the live-capture filter. After these checks
pass, the publisher archives the prior journal as
`publication-result-recovered-<timestamp>.json` and reports
`recoveryArchivePath`.

Use at most two ordinary re-runs for one stalled batch without forward progress
and at most `K + 2` re-runs across a `K`-batch review. Stop and escalate when a
limit is exhausted. In a proactor handoff, repeat the destination-specific
`review check` ownership check before every re-run and continue only on an
accepted result.

GitHub staging may cleanly rebuild an unsubmitted batch at most twice after its
initial attempt. A rebuild discards only pending reviews authored by the
authenticated account. It never happens after submission begins. Explicit
rate-limit refusals remain bounded and retryable in process. Submit recovery
uses one `REVIEW_STATE` read per delayed-commit poll, retries submission on the
same review, keeps ambiguity sticky, and never submits again after an accepted
receipt. GitHub verifies a completed review after submission; it performs no
pre-submit finding verification. Batched `nodes(ids:)` reads verify thread
receipts. Follow-up reconciliation runs after the final batch and does not
reopen a thread when external comments follow the owned reply.

For an incompatible journal, a terminal prior result, a different intent after
any submission or possible submission, contradictory live state, or an
Azure DevOps journal with any attempted remote write, preserve
`publication-result.json` and require manual reconciliation. Azure DevOps
comments and votes publish immediately and have no disposable draft boundary.
An Azure DevOps journal with no attempted remote writes and a compatible target
may start fresh. A different GitHub intent may start fresh only when every
prior batch is unsubmitted and every follow-up operation remains pending.
Never edit, move, delete, or replay the journal to bypass these checks.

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
