# Native command recipes

Run commands directly through the installed `ss-ai` executable (resolved from
`PATH` first, then `$CARGO_INSTALL_ROOT/bin/ss-ai`, `$CARGO_HOME/bin/ss-ai`,
or `~/.cargo/bin/ss-ai`, with `.exe` on Windows). Expand named
placeholders rather than writing state-management scripts. JSON supplied to
batch commands is a request, not the retained workflow state.
All commands return JSON; nonzero exits and stderr diagnostics are explicit
failures, not permission to stop at recoverable staleness. Let an in-flight
command finish rather than starting a duplicate. Write JSON and free-text
request payloads with whichever native file-writing tool is available (`create`
or `apply_patch`, using `*** Add File` for a new file), pass their paths with `--batch-path`,
`--conclusions-path`, `--synthesis-path`, `--rationale-path`, or
`--attribution-path`, and read generated files with `view`. Do not use
PowerShell serialization or quote-escaping tutorials.

| Placeholder | Value |
| --- | --- |
| `REPOSITORY` | Supported HTTPS repository browser URL for the active entry in skill stage 1's ordered repository list. Supplied once to `discover` and persisted in `RUN`. |
| `RUN` | Fresh absolute session-state path for the active repository's run JSON. Use a separate path for every repository. |
| `SKILL_ROOT` | Absolute sibling `ss-review` skill directory used to prepare focus areas. |
| `FOCUS_AREAS_SESSION` | Fresh, empty **absolute** session-state directory for user-scoped focus-area preparation. |
| `SOURCE_DIRECTORY` | Exact `sourceDirectory` returned by `snapshot-instructions`. |
| `REPOSITORY_SCHEDULE_PATH` | Absolute output path of the natively materialized multi-repository `repository-schedule-plan` file. Omit this input for a convenient single-repository scalar invocation. |
| `FOCUS_ASSIGNMENT_OUTPUT` | Fresh absolute output directory for the Stage 2 worker assignment. |
| `CONTINUATION_PATH` | Absolute retained `FocusAreasContinuation` v2 path used only when replacing a Stage 2 owner. |
| `FOCUS_AREA_ID` | Next focus-area identifier returned by `focus-areas`. |
| `POLICY` | Absolute path to this installed skill's `significance.md`. |
| `TENANT` | User-selected Azure tenant for the active repository; supplied once to `discover` (omit when not supplied) and persisted in `RUN`. |
| `PR` | Positive PR identifier returned by discovery. |
| `AFTER_PR` | `nextAfter` from the previous results page. |
| `AFTER_CHANGE` | `nextOffset` from the previous assessment page. |
| `REFERENCE` | `policy`, `discussion`, a returned `CHANGE_ID:patch`, optional full-side `CHANGE_ID:old` / `CHANGE_ID:new`, or an exact context reference returned by `source-context`. |
| `SOURCE_CHANGE` | Exact changed-path ID; never `cumulative`. |
| `SIDE` | `old` or `new`, selecting a captured readable side. |
| `START_LINE` | Positive one-based first line in that side. |
| `LINE_COUNT` | Positive count of complete existing lines to examine. |
| `OFFSET` | `nextOffset` from the previous evidence read, initially zero. |
| `CHANGE` | Exact returned change ID, or `cumulative`. |
| `DISPOSITION` | `insignificant`, `significant`, or `uncertain`. |
| `RATIONALE_PATH` | Path of a text file containing a concise semantic judgment grounded in the returned evidence. |
| `PREVIOUS` | Current `decisionDigest` or `cumulativeDigest` when deliberately replacing a judgment; omit the argument for a new judgment. |
| `ATTRIBUTION_PATH` | Path of a text file containing the user's required agent attribution, such as `[Copilot speaking]`. |
| `BATCH_PATH` | Path of a compact JSON request file written with whichever native file-writing tool is available (`create` or `apply_patch`, using `*** Add File` for a new file). |
| `CONCLUSIONS_PATH`, `SYNTHESIS_PATH` | Paths of the grouped-conclusions and final-synthesis JSON files. |

# Stage 1: discovery and history

The native commands accept one repository per run. Execute the recipes for the
active repository, complete its final results, then repeat them with the next
repository URL and a fresh run path. Do not pass a repository list to one native
run.

For a multi-repository invocation or schedule, materialize the ordered plan
before any repository receives remote work:

```powershell
ss-ai workflow prepare-repository-schedule --output-path "{{REPOSITORY_SCHEDULE_PATH}}" {{REPOSITORY_ARGUMENTS}} --policy-path "{{POLICY}}" {{DRY_RUN_ARGUMENT}} {{TENANT_ARGUMENTS}}
```

The strict v1 JSON uses `schemaVersion`, `dryRun`, `policyPath`, and
`repositories`; each repository contains `repositoryUrl` and `tenant` (use
`null` for an unresolved optional tenant). Preserve order through repeated
`--repository` arguments and do not reinterpret the materialized plan. Read the
receipt's `repositoryCount`, `sha256`, and `dryRun`; stop on a nonzero exit.
A single-repository scalar
invocation can omit this plan and proceed with the repository and optional
tenant values directly.

```powershell
ss-ai autoreapprove discover --repository-url "{{REPOSITORY}}" --state-path "{{RUN}}" --policy-path "{{POLICY}}" --tenant "{{TENANT}}" --dry-run
ss-ai autoreapprove results --state-path "{{RUN}}" --after "{{AFTER_PR}}"
ss-ai autoreapprove inspect --state-path "{{RUN}}" --pull-request-id "{{PR}}"
```

Omit `--dry-run` only for an authorized publishing invocation. Omit `--tenant`
when not supplied. The mode and policy are immutable for this repository's run. Read
`items`, `counts`, `state`, `error`, and `nextAfter`; follow all results pages.
Omit `--after` for the first page; later cursors are positive PR IDs.
Inspect only recent nondraft entries requiring assessment. Retain each
inspection's `snapshotDigest`. Scope failures stop the active repository's
run; independent PR failures remain visible while other eligible PRs in that
repository can proceed.
Inspection or refresh can return no item when a PR has become a draft; do not
assess or report that PR.

# Stage 2: preparation and evidence

After at least one inspected PR requires assessment, materialize user-scoped
instruction sources once per invocation. Retain the command result's
`sourceDirectory`, persisted `snapshotPath`, and `externalFileCount`:

```powershell
ss-ai workflow snapshot-instructions --session-state "{{FOCUS_AREAS_SESSION}}" --skill-root "{{SKILL_ROOT}}" --user-instructions-only
```

The snapshot result must report `externalFileCount`. If it is zero, use the
verified-empty focus-area session directly and skip cache restore and
generation. Otherwise restore and validate the cache:

```powershell
ss-ai workflow restore-focus-area-cache --session-state "{{FOCUS_AREAS_SESSION}}" --input-directory "{{SOURCE_DIRECTORY}}" --skill-root "{{SKILL_ROOT}}" --recipe-path (Join-Path "{{SKILL_ROOT}}" "prepare-focus-areas.md") --cache-directory "{{CACHE_DIRECTORY}}" --generator-profile "gpt-6.1-terra" --freshness-days 7
ss-ai workflow validate-focus-area-artifacts --session-state "{{FOCUS_AREAS_SESSION}}"
```

`CACHE_DIRECTORY` is the absolute
`~/.copilot/cache/ss-review/focus-areas/v1` path. Run validation only after a
`Hit`. On a miss, or after validation confirms `cache: "Miss"` with
`reason: "ValidationFailed"`, create the Stage 2 assignment. Do not copy roots
or `workflowData` into the dispatch. The orchestrator retains the immutable
`preparationIdentity` and original `FOCUS_AREAS_SESSION`. The native
assignment binds the persisted source snapshot and workflow data:

```powershell
ss-ai workflow worker-assignment --phase focusAreasStage2 --session-state "{{FOCUS_AREAS_SESSION}}" --output-directory "{{FOCUS_ASSIGNMENT_OUTPUT}}" --skill-root "{{SKILL_ROOT}}"
```

For a replacement Stage 2 owner, use the otherwise identical command with
`--continuation-path`:

```powershell
ss-ai workflow worker-assignment --phase focusAreasStage2 --session-state "{{FOCUS_AREAS_SESSION}}" --output-directory "{{FOCUS_ASSIGNMENT_OUTPUT}}" --skill-root "{{SKILL_ROOT}}" --continuation-path "{{CONTINUATION_PATH}}"
```

The first launch omits this argument and starts the retained generation with
`begin-focus-area-generation`.
Replacement dispatch resumes the retained `preparationState` and
`continuationStage` directly. Neither form reruns snapshotting, begins a new
generation on replacement, restores a cache, or weakens the degraded-expansion
approval prohibition.

Read the result's `assignmentPath` and `dispatchPrompt`, retain the immutable
assignment path, and forward `dispatchPrompt` verbatim to
`ss-review-prep-nested` with the fixed role and bounded execution settings. Do
not summarize, truncate, rewrite, or replace the generated prompt with only
the assignment path. On initial dispatch, require the assignment's
`sourceSnapshotPath` to match the retained Stage 1 `snapshotPath` from
`snapshot-instructions`. On replacement dispatch, require
`sourceSnapshotPath` to match the validated continuation's generation-local
`sourceSnapshotPath`. A failure is a Stage 2 preparation failure and blocks
`prepare`.

For an inspected snapshot, prepare and reserve in one tool call. Focus-area
readiness is validated before the PR's examination budget starts. The first
command must succeed before the reservation is attempted:

```powershell
$scope = @('--state-path', '{{RUN}}', '--pull-request-id', '{{PR}}')
ss-ai autoreapprove prepare @scope --focus-areas-session '{{FOCUS_AREAS_SESSION}}' &&
ss-ai autoreapprove start-worker @scope
```

Inspect the returned progress and budget before dispatch. A failed command,
an unexpected response, or `assessmentBudget.exhausted: true` stops dispatch and
requires reporting or recovery. While `assessmentBudget.exhausted` is `false`,
dispatch the primary worker (never embedding instruction text in its prompt).
When `synthesize` returns `status: "awaitingFocusAreaChecks"`, reserve all
available deterministic batches in one atomic call:

```powershell
$scope = @('--state-path', '{{RUN}}', '--pull-request-id', '{{PR}}')

ss-ai autoreapprove advance-focus-areas @scope --skill-root '{{SKILL_ROOT}}' --executable '{{SS_AI}}' --max-concurrent 16
```

| Placeholder | Description |
| --- | --- |
| `RUN` | Absolute run path. |
| `PR` | Positive pull-request identifier. |
| `SKILL_ROOT` | Absolute installed `ss-autoreapprove` skill root. |
| `SS_AI` | Absolute resolved `ss-ai` executable path. |

`dispatchBatches` can reserve up to sixteen live attempts. `wait` means all
capacity remains active; `activeAttempts` carries every live attempt's batch
ID, attempt ID, snapshot digest, assignment digest, and assignment path for
recovery. Re-calling the command safely re-emits interrupted `Dispatching`
attempts. Pass only the returned assignment path and bounded identifiers in
each worker prompt.

When a dispatch or worker outcome is uncertain, reconcile its exact identifiers:

```powershell
ss-ai autoreapprove reconcile-focus-area-batch @scope --snapshot-digest '{{SNAPSHOT}}' --batch-id '{{BATCH_ID}}' --attempt-id '{{ATTEMPT_ID}}' --assignment-digest '{{ASSIGNMENT_DIGEST}}' --outcome '{{OUTCOME}}'
```

| Placeholder | Description |
| --- | --- |
| `SNAPSHOT` | Snapshot digest copied from the immutable assignment. |
| `BATCH_ID` | Stable batch identifier returned by `advance-focus-areas`. |
| `ATTEMPT_ID` | Current monotonic attempt identifier. |
| `ASSIGNMENT_DIGEST` | Canonical assignment digest returned by `advance-focus-areas`. |
| `OUTCOME` | Explicit `failed`, `uncertain`, or `abandoned` reconciliation outcome. |

`OUTCOME` accepts `failed`, `uncertain`, or `abandoned`; failed and abandoned
attempts free capacity for a fresh monotonic revision. Stop after an inline
response reports `status: "complete"`. Later workers may report
`alreadyComplete` with `outcome: "shortCircuited"` after an earlier accepted
queue prefix establishes significance. Only a completed native assessment may
proceed to publication.

Do not invoke `assessment` or any evidence-read/judgment command below in the
orchestrator; those commands belong exclusively to assessment and focus-area
workers.

```powershell
ss-ai autoreapprove assessment --state-path "{{RUN}}" --pull-request-id "{{PR}}" --after "{{AFTER_CHANGE}}" --compact --limit 100
ss-ai autoreapprove read-batch --state-path "{{RUN}}" --pull-request-id "{{PR}}" --batch-path '{{BATCH_PATH}}'
ss-ai autoreapprove unit-read-plan --state-path "{{RUN}}" --pull-request-id "{{PR}}" --reference discussion --after "{{AFTER_UNIT}}" --limit 100
ss-ai autoreapprove read-units --state-path "{{RUN}}" --pull-request-id "{{PR}}" --reference discussion --after "{{AFTER_UNIT}}" --count "{{UNIT_COUNT}}" --read-token "{{READ_TOKEN}}"
ss-ai autoreapprove read --state-path "{{RUN}}" --pull-request-id "{{PR}}" --reference "{{REFERENCE}}" --offset "{{OFFSET}}"
ss-ai autoreapprove source-context --state-path "{{RUN}}" --pull-request-id "{{PR}}" --change-id "{{SOURCE_CHANGE}}" --side "{{SIDE}}" --start-line "{{START_LINE}}" --line-count "{{LINE_COUNT}}" --limit 16384
ss-ai autoreapprove source-context-batch --state-path "{{RUN}}" --pull-request-id "{{PR}}" --batch-path '{{BATCH_PATH}}'
```

Preparation returns only `snapshotDigest`, `assessmentProtocol`, `state`, and
`progress` with preflight counts. Do not print the complete reservation or
retained run. Worker inventory, context bindings, digests, document reads, and
tokens belong to `assessment`, not preparation.
In assessment metadata, `readToken` identifies immutable
evidence and registered context; `stateToken` identifies the current semantic
assessment state. Independent evidence reads do not change it, but a judgment
still requires the current evidence receipts. Reserve each worker with `start-worker` before
dispatch; its returned `assessmentBudget` shows reservations and limits.
Follow `nextOffset` through the assessment inventory, even when a page contains
fewer changes than requested. Use each change's `oldLineCount` and
`newLineCount` to keep context requests within the captured source. Native metadata and evidence responses fit within
16 KiB of pretty-printed UTF-8 JSON, including the final newline. The read
character limit is an upper bound; JSON escaping and multibyte text can shorten
a page. Do not print the retained run. If a tool truncates delivery, reduce
the requested batch and replay the same offsets before continuing.

A batch request has the shape
`{"readToken":"TOKEN","items":[{"reference":"policy","offset":0,"limit":1024},{"reference":"discussion","offset":0,"limit":1024}]}`.
Use distinct references and positive limits. The response has `items`, a
`stateToken`, and the `readToken`. Obtain progress from `assessment` when needed.
Each item carries its own `nextOffset` and `contentDigest`. Multiple batches
may use the same read token
for independent references without waiting for receipt updates. A continuation
of a mutable semantic record must also supply the preceding `contentDigest`;
ordinary `read` accepts only its first page, so use `read-batch` for further
pages. Registering source context changes the read token; use the new token
returned by `source-context`. A batch
whose combined response exceeds the native limit fails without committing any
receipts; retry smaller batches. If a batch rejects a token after context was
registered, use `assessment` to get the current token and retry undelivered
pages at the same offsets in the same worker. This is not snapshot staleness.
If the host truncates a successful response,
reacquire a fresh `readToken` with `assessment` and repeat those pages before
proceeding. Repeated pages do not prove that the worker understood them.

`unit-read-plan` returns windows selected from actual serialized unit responses,
including escaped text and metadata. Follow `nextOffset` to enumerate the plan;
the returned `after` and `count` values select independent windows for
`read-units`. The plan records no evidence receipts. A unit that does not fit
entirely in its window reports `nextOffset`; continue it with `read-batch`.
Read any binding not included inline. If context registration changes the read
token, acquire the new token and retry undelivered windows.

`documentReads` reports `reference`, `totalCharacters`, nullable `readOffset`,
and `complete` for policy and discussion. Each present source side exposes its
`content.kind`; text includes the same `content.progress` fields. Null read
offset means no receipt, including for an empty document. Use this progress
to find missing work, not to infer another worker's knowledge.
`pendingChangeCount` and `nextChangeOffset` locate unjudged source.
Reading assessment metadata after completion does not consume the assessment
budget. Native completion freezes assessment time even if the parent observes
the result late. Publication still checks freshness within its own bounded
window; `publicationTimeout` diagnoses a slow finalizer, not a slow assessor.
The compact inventory represents `old` and `new` as paths or null rather than
side metadata. Required patch documents still contain complete source bindings
and content classifications. Omit `--compact` when full side metadata is needed.
Each change exposes `requiredPatch` with the same progress fields and `hunkCount`.
For approval, read the captured policy, discussion, and every required patch document. Evidence
responses contain `text`, `totalCharacters`, `complete`, and `nextOffset`; consume contiguous
pages until complete. A side without readable text cannot support an
insignificant decision. Do not substitute an arbitrary checkout or target tip.

Patch documents bind the snapshot, change ID, endpoint objects, paths, modes,
and content classifications to complete exact hunks. Additions/deletions include
all available text; rename/mode-only changes still have required documents.
The comparison includes merge-derived content and force-push removals, never
a three-dot PR diff. `sourceEvidenceDigest` binds the manifest.

Use `source-context` when surrounding captured code is necessary. It registers
the range and returns its first bounded page plus a stable `reference` and
exact `context` binding. Continue through `read` using that reference and
`nextOffset`. Repeated identical requests are idempotent. Inspect
`requestedContextCount` and `nextContextReference` at assessment and change level
to resume required context. Full `:old` / `:new` reads remain available as
optional context. All offsets count Unicode scalar values, not UTF-8 bytes.
Registering a new range removes affected conclusions and their dependents.
After reading the range, rebuild the missing records.
Invalid or unavailable requested context is a retained incomplete-evidence
failure, never a reason to publish a needs-review notice. Finalized assessments
allow replay of existing evidence but no new ranges.

Discussion is a compact semantic document, not approval bookkeeping. Preserve
the distinction between review bodies, comments, and replies. GitHub comments
use `hunkReference` to locate exact historical excerpts in the document's
`hunks` table; read every shared excerpt and interpret it using each comment's
own path and revision. Identical excerpt text does not merge comments.
The native `discussionDigest` binds the complete document. Do not reconstruct
discussion from the retained run or skip outdated or repeated objections.

When `selfRequestCount` is nonzero, read the immutable, strongly typed request
extraction through native paging:

```powershell
& '{{SS_AI}}' autoreapprove read-self-authored-requests --state-path '{{RUN}}' --pull-request-id '{{PR}}' --offset '{{OFFSET}}' --limit '{{LIMIT}}'
```

| Placeholder | Description |
|-------------|-------------|
| `RUN` | Absolute discovery run path. |
| `PR` | Pull-request number in the run. |
| `OFFSET` | Character offset from the preceding `nextOffset`. |
| `LIMIT` | Positive character limit; native output remains bounded to 16 KiB. |

Stop if the command reports a stale snapshot or malformed receipt. Continue
until `complete` is true; native delivery receipts, not copied bodies or
booleans, establish inspection. Core refusals may use complete `discussion` or
`self-requests` delivery. A zero request count permits skipping this read.

Repeating `prepare` preserves reads and judgments. A replacement worker follows
the inventory and reacquires the evidence it needs; earlier receipts do not
establish that worker's knowledge. Retain judgments unless deliberately
replacing them with their current digests. Never edit the run JSON or recreate
the assessment to resume it. Direct `assessmentProgress` reports required
document and context delivery separately from changed-path judgments.
Transport fragment counts describe the manifest, not unfinished unit work.

```powershell
ss-ai autoreapprove units --state-path "{{RUN}}" --pull-request-id "{{PR}}" --after "{{AFTER}}" --limit "{{LIMIT}}" --reference "{{DOCUMENT}}"
ss-ai autoreapprove read-next --state-path "{{RUN}}" --pull-request-id "{{PR}}" --read-token "{{READ_TOKEN}}"
ss-ai autoreapprove read-next --state-path "{{RUN}}" --pull-request-id "{{PR}}" --read-token "{{READ_TOKEN}}" --change-id "{{CHANGE}}"
ss-ai autoreapprove checkpoint --state-path "{{RUN}}" --pull-request-id "{{PR}}"
```

Additional placeholders:

| Placeholder | Value |
| --- | --- |
| `DOCUMENT` | Optional original document filter, `discussion` or `CHANGE_ID:patch`; omit the option to enumerate every unit. Offsets apply to the selected list. |

Other placeholders retain their definitions above/below. Follow each returned
`nextOffset`. Unit metadata gives exact ranges and bindings, but direct
assessments need no unit or discussion notes. `read-next` derives bounded batches
and continuation offsets for policy, discussion, patches, and requested context.
Repeat `--change-id` to deliver policy and the selected changes' patches and
context without waiting for unrelated documents. An empty selected batch means
that selection is delivered, not that the whole assessment has coverage.
Read every returned page; complete delivery does not prove comprehension.
Replacements invalidate dependent records. `checkpoint`
is for a context-pressure handoff after new semantic work, not for each batch.

For a compact unit list, add `--compact`; each item retains its unit ID,
character count, evidence reference, binding reference, and read offset.
Read units by their returned `unit:` references and any separately returned
`binding:` references. Each unit starts at offset zero independently, so batches
using the same current `readToken` can be issued together. All units and their
bindings must be delivered to establish complete coverage of the original
document. A source-context registration changes the token; finish outstanding
batches before registering context or retry with the new token.

# Stage 3: judgments and completion

```powershell
ss-ai autoreapprove conclude --state-path "{{RUN}}" --pull-request-id "{{PR}}" --conclusions-path '{{CONCLUSIONS_PATH}}'
ss-ai autoreapprove synthesize --state-path "{{RUN}}" --pull-request-id "{{PR}}" --synthesis-path '{{SYNTHESIS_PATH}}'
ss-ai autoreapprove complete-partial --state-path "{{RUN}}" --pull-request-id "{{PR}}" --change-id "{{CHANGE}}" --rationale-path '{{RATIONALE_PATH}}'
```

| Placeholder | Value |
| --- | --- |
| `CONCLUSIONS_PATH` | JSON file containing grouped semantic conclusions using native short references and the latest state token. |
| `SYNTHESIS_PATH` | JSON file containing the independent final outcome, combined reasoning, material discussion, and optional unresolved concerns or additional evidence. |
| `CHANGE`, `RATIONALE_PATH` | Examined significant change reference and text file containing an evidence-backed partial-refusal synthesis. |

Use the input examples in [worker recipes](assessment-commands.md#stage-2-conclusions-and-completion).
Native code expands each group's members into exact evidence-bound coverage and
conditional replacements; it returns progress and the current state token.
One final synthesis binds all final conclusions, complete discussion, policy,
and requested context, validates coverage, and completes atomically. No separate
note, check enumeration, empty checks, or per-path essays are required.
Significant or uncertain members and unresolved concerns prevent renewal.
A replacement worker must reacquire evidence needed for its own reasoning.

Full synthesis requires all mandatory patches and requested ranges, policy,
discussion, and every change conclusion. `complete-partial` instead permits
only an examined significant refusal and explicitly retains incomplete coverage.
It cannot disguise missing evidence as significance or authorize approval.
Delivery, context, and worker limits remain incomplete work, not uncertainty.
Completion returns `needsReview`, `failed`, `wouldReapprove`, or
`readyToReapprove`; only the last permits publication.
Completed significant or uncertain assessments in a live run require the orchestrator's native `notify` command;
workers stop after completion and never publish. Dry runs do not notify.
An uncertain evaluation returns `failed` with a diagnostic and keeps the run
partial; it is not a completed no-work result.

# Stage 4: publication and recovery

```powershell
ss-ai autoreapprove refresh --state-path "{{RUN}}" --pull-request-id "{{PR}}"
ss-ai autoreapprove publish --state-path "{{RUN}}" --pull-request-id "{{PR}}" --attribution-path '{{ATTRIBUTION_PATH}}'
ss-ai autoreapprove notify --state-path "{{RUN}}" --pull-request-id "{{PR}}" --attribution-path '{{ATTRIBUTION_PATH}}'
ss-ai autoreapprove results --state-path "{{RUN}}"
```

For `staleEvidence` or `staleDuringExecution` from any stage, stop the old PR
worker, read `results`, and call `refresh`. It accepts stale assessments
without a completed publication and performs no remote writes. It consumes
one of two persisted recovery attempts before reacquiring evidence; interrupted
capture resumes with ordinary `inspect` rather than consuming another attempt.
Follow stale refresh results with another `refresh`. Once the budget is used,
the next stale refresh request records `retryExhausted`, leaves the run partial,
and does not capture or write again. `staleRecovery` in each result item reports
`attempts`, `limit`, and `exhausted`. Never start another run to reset this budget.

After `refresh` succeeds, subsequent commands infer the refreshed active
snapshot from `RUN`. Stop the previous PR worker completely before calling
`refresh`, and if assessment is still required, dispatch a fresh worker to
prepare, read, judge, and complete against the refreshed snapshot, then publish
or notify that new assessment. Commands carrying stale read or state tokens
from an earlier snapshot are rejected. Current approval standing, active notices,
and lost authority instead follow their returned nonassessment outcomes.
An uncertain assessment's stale notification remains recoverable and does not
erase its uncertainty diagnostic.

GitHub publication submits an approval bound to the assessed source SHA.
ADO preserves the account's positive vote strength using `isReapprove`;
the API has no atomic source-SHA precondition. A successful provider response
finishes the operation without later provider calls. Never substitute a direct
vote write. Report a request error or unknown outcome and do not automatically
resend it in the same attempt. Do not interpret a `failed` run as no remote change.
Publication or notification can also return no item when preflight finds a
draft; do not report or perform further work on that PR.

`notify` accepts only a completed significant or uncertain live assessment. It refreshes
source and decision evidence, posts an attributed standalone Markdown comment
containing only reasons for withholding reapproval, and verifies its hidden
marker. It then dismisses captured account-owned GitHub approvals or resets
captured positive ADO participation by removing that reviewer assignment.
Already-cleared approvals need no write. It preserves independent later
approvals and nonpositive votes; ADO has no atomic reviewer-change precondition.
Reset permission errors and unknown effects
remain explicit failures even when the comment exists.
Repeating the original command with the same utility version and
supported run schema reconciles the same intent without posting again.
Only a reset with no prior request may start during recovery; an uncertain
or refused reset is never resent automatically.
Incompatible schemas fail without modifying records or performing provider
effects; do not recover them through a different-version utility.
Preserve an unknown comment attempt for reconciliation. Never call `notify` for
a dry run, an existing active marker, missing approval authority, or a tooling
failure without a completed assessment. Uncertain assessments retain their
failure diagnostic and partial run status after notification.

Follow every final `results` page. Each in-range item supplies its title and
URL for the linked summary, `assessmentReason` for a completed judgment,
`reviewNotice` (`commentId`, `createdAt`, `rationale`) for a current or retained
needs-review comment. `alreadyValid` does not identify who or what submitted the
account's approval.
