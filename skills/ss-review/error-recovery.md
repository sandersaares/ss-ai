# Review workflow error recovery

This policy applies to `ss-review`, its bounded workers, and
`ss-review-proactor`. An unsuccessful command blocks dependent work, not
automatic recovery. Correct orchestration mistakes and retry safe transient
failures without asking the user. Never use an error as evidence of completion,
empty work, or approval.

Missing required dispatch capability follows [ss-review's execution-capability
gate](SKILL.md#execution-ownership-and-user-decisions). Internal work uses the
runtime task tool; recovery cannot substitute `create_session`, app
project/chat sessions, session messaging, inline child work, or downgraded
spawn settings. A bounded worker that lacks the task primitive or one required
setting stops at that gate and returns one `NESTED_TASK_DISPATCH_REQUIRED`
hand-back containing the exact task, inputs, settings, mode, expected output,
state paths, synchronous continuation, and reason. The owning orchestrator
dispatches that task natively and resumes the same worker or a fresh runtime
task with the retained state and exact validated result.

Only an explicitly authorized whole-review handoff may select an app child
session, and that authority never transfers to internal workers. If
incompatibility is discovered after work began, preserve the cycle identity,
manifest, journals, artifacts, preparation generation, and known handles.
Reconcile active or uncertain dispatches before transferring orchestration or
replacing workers, then use [phase 2's existing assignment and resume
procedure](SKILL.md#phase-2-review) for unfinished review work.

# Stage 1: diagnose the failed operation

Check the exit status and diagnostic before using output. Retain the failed
command, absolute artifact paths, current phase, and any journal or receipt.
Distinguish these cases:

| Failure | Action |
| --- | --- |
| Orchestration mistake, such as a wrong input path, omitted argument, shell quoting error, or invalid agent-authored draft | Correct the diagnosed cause using the assignment, command recipe, and existing artifacts, then retry the affected operation when safe under stage 2. Do not ask the user to repair the agent's invocation. |
| Transient failure, such as throttling, a temporary connection or service failure, or lock contention | Use the command's documented retry handling first. Retry safe reads or local operations within the bounded budget below, honoring service retry guidance and waiting for a known competing command to finish. |
| Unrecoverable external failure, such as HTTP 403 permission denial or authentication requiring user action | Stop the affected workflow and report the diagnostic and required action. Do not repeatedly retry, change identity, bypass permissions, or install tools without the required consent. A documented command-specific exception still applies. |
| Unknown outcome of a remote write, inconsistent durable state, or a required human decision | Apply stage 2 before any retry. Preserve the state and pause when reconciliation or a real user's answer is required. |

For an orchestration mistake, verify input/output roles before retrying. A
missing intended output is not a missing prerequisite. If an actual prerequisite
is missing, resume its authorized producer when safe rather than fabricate an
empty artifact. Repair invalid drafts through the maintained writers and
validators; do not weaken schemas, erase progress, or reconstruct journals from
memory.

For transient failures without a command-specific budget, allow at most three
total attempts at the affected safe operation. This allows temporary disruption
to clear without creating an indefinite retry loop. Do not reset the budget by
replacing a worker. For orchestration mistakes, retry only after a concrete
correction; an unchanged repeated error requires a new diagnosis, not blind
repetition. If no safe recovery remains, report what was attempted and the
remaining blocker rather than claim success.

# Stage 2: establish whether a retry is safe

Local reads and PR-context queries may be retried after correction. Keep all
evidence access within `pwsh-calls/query-pr-context.md`; an error never permits a
raw capture read, alternate provider fetch, or unbounded page accumulation.
Use the saved reader's replay or explicit restart rules, not a guessed cursor.
Local writes use their documented idempotent retry or resume procedure and
preserve findings, classifications, human feedback, and coverage.

Before repeating a command capable of external writes, establish from the
failure stage and maintained journal or receipt whether any write was attempted.
A timeout, lost response, absent output, or missing receipt does not prove
that nothing reached the service. A read-only step inside a write-capable
command does not make the whole command safe to restart.

Retry a corrected pre-write invocation only when evidence establishes that no
remote write was attempted and the command's lifecycle permits re-entry.
Honor documented transport retries for definite refusals, such as explicit
rate-limit responses. Never blindly replay a possibly successful claim,
reviewer registration, overview publication, review submission, or tracker
creation. Preserve claim journals and publication records; do not delete or move
them aside to enable a retry. Final review publication has one additional
native recovery path: `--resume-discarded-publication` may retry only a failed
GitHub attempt whose journal confirms successful deletion of its pending
draft, no in-flight operation or submitted-review readback, no attempted reply,
and no successful or ambiguous completion. The command archives the exact
journal before retrying. It does not permit recovery from a failed or uncertain
discard, an attempted reply, or another ambiguous write; those states still
require the documented human reconciliation. Where the command requires human
reconciliation after an attempted or ambiguous write, retain that requirement.
Successful publication is not replayed to repair a later cleanup failure.
The final-review publisher has one command-specific exception: after an
ambiguous GitHub submission response, it performs read-only completed-review
verification and accepts the transaction only when the exact review is visible.
It also reads follow-up thread state before reopening and after an ambiguous
reopen response. Treat proven
reconciliation as completion; do not ask the user to inspect the pull request.
If the command's reconciliation fails, retain the human-reconciliation
requirement and never resubmit.

# Stage 3: resume only the affected work

After recovery, verify the required output and continue from the failed step,
not from selection or the start of the review. Keep unrelated preparation and
review workers running unless their own inputs are invalid or stopping them is
necessary for safe repair. A bounded worker that cannot recover reports the
diagnostic, attempted corrections, paths, and unresolved work to the review
orchestrator; it does not ask the user or cancel other workers. The review
orchestrator applies this same policy before escalating.

Human approval gates remain hard suspension points. Recovery cannot supply
audit decisions, merge approval, installation consent, or publication
adjudication. Preserve explicit best-effort outcomes, such as overview
publication limitations and Markdown rendering fallback, instead of turning
them into a failed review.
