# Stage 1: prepare a bounded assignment

Write the resolved review scope as immutable prose in `scope.md` in session
state before inventory preparation. It must state `Review mode`, `Content
boundary`, `Source revision`, `Comparison`, `Pre-existing findings`, and
`Repository instructions` exactly as selected during scope resolution. An
existing-state review uses `Comparison: none` and includes the selected
existing content at the pinned commit or immutable directory/working-tree
snapshot; a change review names its exact baseline or provider capture and an
immutable working-tree diff when uncommitted content participates. Do not
derive these fields again from a mutable branch or working directory when
creating an assignment.

Use this builder for Phase 1 assignments, Phase 2 replacements or retries,
targeted Phase 2C writeup retries, single Phase 3 adjudication retries, and
Phase 5 auto-approval. New claims use `prepare-next-reviewers`,
`prepare-next-filter-groups`, `prepare-next-writeups`,
`prepare-writeup-assignments`, or `prepare-adjudicator-assignments`, which
atomically prepare assignments. Pass
the original `scope.md` path to preparation replacements and resumed work.
Phase 2B `review` assignments instead pass the exact manifest-snapshotted
`scopePath` from initialization, including replacements; do not reinterpret or
copy it. The bound scope bytes are part of every assignment, so a changed scope
is an explicit new assignment input rather than recoverable review state.

An explicit pull request freshness transition is the one in-review exception:
when reviewed commits move, create a distinct immutable scope snapshot for the
checked capture, for example `scope-refresh-{{CAPTURE_PREFIX}}.md`, and use it
for the regenerated inventory, references, and overview assignments. Preserve
the original content boundary and authorizations, change only the pinned source
and comparison identities, and retain every earlier snapshot and assignment.
Do not pass the refreshed snapshot to a replacement for original review work;
that replacement remains bound to the original scope and inventory.

Do not delegate or include `SKILL.md` itself.

```text
ss-ai workflow worker-assignment --phase "{{PHASE}}" --session-state "{{SESSION_STATE}}" [--scope-path "{{SCOPE_PATH}}"] --output-directory "{{ATTEMPT_DIRECTORY}}" --skill-root "{{SKILL_ROOT}}" [--expected-commit "{{PINNED_COMMIT}}"] [--expected-generation "{{SOURCE_GENERATION}}"]
```

| Placeholder | Description |
| --- | --- |
| `PHASE` | `references`, `focusAreas`, `focusAreasStage2`, `overview`, `filter`, `review`, `autoApprove`, `writeup`, or `adjudicate`. |
| `SESSION_STATE` | Absolute review session-state directory containing the prepared inputs. |
| `SCOPE_PATH` | Absolute path to the prose scope document. Required for every phase except `focusAreasStage2`. |
| `ATTEMPT_DIRECTORY` | New absolute directory for this assignment attempt. Keep previous attempts for recovery. |
| `SKILL_ROOT` | Absolute path to the existing `skills/ss-review` directory. Do not pass the `ss-ai` executable path. |
| `PINNED_COMMIT` | Current full pinned commit, when the source record is commit-pinned. |
| `SOURCE_GENERATION` | Current source generation expected before the assignment can be published. |

Every phase except the user-instructions-only `focusAreasStage2` case requires
`review-source.json`. For that exception, omit both `--expected-commit` and
`--expected-generation`, and do not authorize repository instructions. The
verified active instruction snapshot must report
`mode: "UserInstructionsOnly"`. If `review-source.json` is present, the builder
still verifies it and binds non-null `sourceRoot` and `sourceGeneration`;
invalid or expectation-mismatched source authority fails the assignment.

For `review`, use the manifest-snapshotted `scopePath` as `SCOPE_PATH` and add
`--manifest-path "{{MANIFEST_PATH}}" --reviewer-id "{{REVIEWER_ID}}"`; the
builder selects the immutable inventory paths, focus area, and private queue
directly from that manifest and rejects a different scope path. Prepared
assignments resume their artifacts and exclusions even on first dispatch.
Entirely excluded focus areas are not dispatchable. For a replacement add
`--resume` after confirming the previous worker has stopped. Preparation
retries use a new attempt directory without `--resume`.

For `filter`, use the snapshotted scope from the filter manifest and add
`--filter-manifest-path "{{FILTER_MANIFEST_PATH}}" --group-id "{{GROUP_ID}}"`.
Pass the manifest's `includePreExisting` and `repositoryInstructions` values
through the matching switches exactly. The builder rejects conflicting scope,
flags, unknown groups, and normal review-only options. Its assignment binds
`prompt`, `scope`, `workflowData`, `focusAreaCatalog`, and `overview`; the
assignment's `groupId` is required by `record-filter-decision`. A replacement
uses a new attempt directory and the same group and filter manifest. It does not
take `--resume`.

For `focusAreas`, retain the snapshot command's `snapshotPath`; the prompt
materializes and restores that source set in the orchestrator-owned Stage 1.
Prepare a `focusAreasStage2` assignment only after a durably confirmed cache
miss or `ValidationFailed` invalidation. Without `--scope-path`, the native
builder binds the real session's active `instruction-source-snapshot.json`,
`preparationIdentity`, absolute skill root, executable, and source snapshot.
The assignment rejects pending restores, cache hits, stale identities, and an
already-active generation. For a replacement owner, add
`--phase focusAreasStage2 --continuation-path "{{CONTINUATION_PATH}}"`.
The strict v2 continuation contains `schemaVersion`,
`preparationIdentity`, `generationId`, `preparationState`,
`sourceSnapshotPath`, `continuationStage`, and a typed
`validatedOutcome`. A batch hand-back uses tagged `kind: "leafBatch"` with the
manifest path and digest, generation, stage, outcome, completed count, and
needs-repair count. `sourceSnapshotPath` must name the generation-local
snapshot and must not be a copied source-root map. The returned
`dispatchPrompt` is the replacement's sole verbatim prompt.

For `writeup`, add
`--manifest-path "{{MANIFEST_PATH}}" --reviewer-id "{{REVIEWER_ID}}"
--writeup-id "{{WRITEUP_ID}}"`. Omit `--resume`; retry the same deterministic
staging path in a fresh attempt directory. Preserve manifest authorizations
through the matching switches.

For `adjudicate`, add
`--candidates-path "{{CANDIDATES_PATH}}" --cluster-index "{{CLUSTER_INDEX}}"
--reviewer-directory "{{REVIEWER_DIRECTORY}}"`. Preserve manifest
authorizations through the matching `--include-pre-existing` and
`--repository-instructions` switches. When `--manifest-path` is available, it
supplies the scope; otherwise pass `--scope-path` explicitly with the matching
authorization switches.

For `autoApprove`, pass `--manifest-path "{{MANIFEST_PATH}}"`,
`--shard-manifest-path "{{SHARD_MANIFEST_PATH}}"`, and
`--shard-id "{{SHARD_ID}}"`. `SCOPE_PATH` is the active immutable
classification scope recorded in that shard manifest, not merely the
historical `review-work` scope. Include `--context-path` exactly when the
manifest includes a capture digest. Preserve the historical manifest's
`--include-pre-existing` and `--repository-instructions` switches. The builder
validates the active pass, review-work and shard manifests, scope, context, and
selected verified source generation before publishing.

```text
ss-ai workflow worker-assignment --phase autoApprove --session-state "{{SESSION_STATE}}" --scope-path "{{SCOPE_PATH}}" --manifest-path "{{MANIFEST_PATH}}" --shard-manifest-path "{{SHARD_MANIFEST_PATH}}" --shard-id "{{SHARD_ID}}" --output-directory "{{ATTEMPT_DIRECTORY}}" --skill-root "{{SKILL_ROOT}}" [--expected-commit "{{PINNED_COMMIT}}"] --expected-generation "{{SOURCE_GENERATION}}" [--context-path "{{CONTEXT_PATH}}"] [--include-pre-existing] [--repository-instructions]
```

For `writeup`, pass `--manifest-path "{{MANIFEST_PATH}}"`,
`--reviewer-id "{{REVIEWER_ID}}"`, and
`--writeup-id "{{WRITEUP_ID}}"`. The builder resolves the pending queue entry,
artifact path, and attempt-bound output. Do not pass `--resume`.

```text
ss-ai workflow worker-assignment --phase writeup --session-state "{{SESSION_STATE}}" --scope-path "{{SCOPE_PATH}}" --manifest-path "{{MANIFEST_PATH}}" --reviewer-id "{{REVIEWER_ID}}" --writeup-id "{{WRITEUP_ID}}" --output-directory "{{ATTEMPT_DIRECTORY}}" --skill-root "{{SKILL_ROOT}}" [--expected-commit "{{PINNED_COMMIT}}"] --expected-generation "{{SOURCE_GENERATION}}"
```

| Placeholder | Description |
| --- | --- |
| `MANIFEST_PATH` | Absolute manifest path returned by work initialization. |
| `SHARD_MANIFEST_PATH` | Absolute active-pass classification shard manifest. |
| `SHARD_ID` | Exact `shard-NNN` identifier selected for the worker. |
| `REVIEWER_ID` | Exact identifier from that manifest or the focus-area queue. |
| `FILTER_MANIFEST_PATH` | Absolute `review-filter/manifest.json` for filter assignments. |
| `GROUP_ID` | Exact claimed filter group for the assignment. |
| `CONTINUATION_PATH` | Absolute `FocusAreasContinuation` v2 file carrying the active generation, generation-local `sourceSnapshotPath`, continuation stage, and typed validated batch outcome. |
| `WRITEUP_ID` | Pending durable writeup identifier for a `writeup` assignment. |

For the Stage 2 handoff, execute the builder without `--scope-path`:

```text
ss-ai workflow worker-assignment --phase focusAreasStage2 --session-state "{{SESSION_STATE}}" --continuation-path "{{CONTINUATION_PATH}}" --output-directory "{{ATTEMPT_DIRECTORY}}" --skill-root "{{SKILL_ROOT}}" [--expected-commit "{{PINNED_COMMIT}}"] [--expected-generation "{{SOURCE_GENERATION}}"]
```

Omit `--continuation-path` only for the first Stage 2 launch. Replacement
dispatch uses it and the native builder rejects a stale generation or source
snapshot. Source expectations are optional only for the source-absent
user-instructions-only case described above.

Add `--context-path "{{CONTEXT_PATH}}"` for a PR review, choosing the intended initial or refreshed capture. `CONTEXT_PATH` is its absolute path. Pass `--repository-instructions` and `--include-pre-existing` only when the scope document records the corresponding authorization. Quote each argument according to the executing shell. A replacement must repeat the original authorizations so its generated prompt cannot silently revert to default change-review or pre-existing-finding behavior.

Use this command for Phase 1 preparation assignments and one-item Phase 2A,
Phase 2B, or Phase 2C replacements. Initial rolling-pool dispatch uses
`prepare-next-filter-groups.md` or `prepare-next-reviewers.md`, which prepare
multiple fresh attempts atomically. On a `review` replacement, pass `--resume`;
on a `filter` replacement, omit `--resume`. Both replacement modes update the
existing coordinator claim and dispatch ledger in place with the fresh
`attemptName`, attempt directory, and assignment path.

On error apply [error recovery](../error-recovery.md). For Phase 1, on success
dispatch the returned `dispatchPrompt` and retain the returned `assignmentPath`.
For a Phase 2 `review`, `filter`, or `writeup` assignment, dispatch the
returned `dispatchPrompt` verbatim, pass the attempt name as the runtime `task`
name, and bind the returned batch and `agent_id` through `bind-dispatch`.
Give each worker only its own complete prompt; do not concatenate, abbreviate,
or replace generated prompts.

For every phase, `dispatchPrompt` is compact and opaque: the bounded-phase
rule, one shell-native reader command, and continuation directive. Forward it
verbatim and never edit, summarize, or replace its paths. The custom agent
definition and materialized `prompt.md` hold the complete recovery, paging, and
static worker policy. The prompt does not embed the recovery document or
`NESTED_TASK_DISPATCH_REQUIRED`. That hand-back remains limited to permitted
Phase 1 `focusAreas` tasks.

If a dispatched Phase 1 focus-area owner returns
`NESTED_TASK_DISPATCH_REQUIRED`, consume its native `handbackPath` with
`pwsh-calls/validate-focus-area-leaf-batch.md`. The owning review orchestrator
dispatches each ready O(1) prompt as an `ss-review-prep` child through the
bounded rolling pool. The command binds the batch manifest, active generation,
identity, digest, ready item, and immutable assignment path. Omit `model`;
the installed profile owns it. Preserve `reasoning_effort: "medium"`, the
manifest's context tier, and mode. Prefer
`mode: "background"`; wait for durable output validation rather than treating
spawn mode as completion.

Independently validate the leaf's durable output before considering it complete.
After validation, call `write_agent` only when the owner handle is confirmed
live and resumable. A non-resumable or terminated owner requires a fresh
`ss-review-prep-nested` owner carrying the retained state and validated child
result. A leaf hand-back or unvalidated leaf result is invalid. Before
redispatching an `ss-review-prep` leaf, rule out a live writer, validate any
durable result, and follow `prepare-focus-areas.md` stage restart and
idempotency rules. Count the initial child launch within three total attempts.
Stop on budget exhaustion or uncertain ownership. Never translate this
hand-back into `create_session`, an app project/chat session, session
messaging, inline child work, envelope forwarding, or a weaker spawn
configuration.

This hand-back rule applies to Phase 1 `focusAreas` preparation. Phase 2
`review` workers do not dispatch nested writeup tasks; they record durable
`pendingWriteups` and return completion with the pending count and paths.

# Stage 2: read and recover

For every phase, the custom agent and materialized `prompt.md` supply bootstrap
recovery before the compact prompt's direct `ss-ai workflow worker-document`
command. Recovery therefore does not depend on a successful first read. The
reader's initial `--all` page carries
the resolved document manifest and live observational file status when a phase
has one. Keep that policy and command in compaction notes. The
reader emits bounded exact slices, including for a single oversized line.
Consume every assigned document through `complete: true` before executing its
phase. Continue with its exact `nextOffset`; never infer completion from a byte
count or summary. The same command is the compaction reload route.

Use `worker-document --all` for the primary read of every assignment. Its
packed envelope defaults to 16 KiB including JSON escaping and the trailing
newline. Continue with `--all --document-id "<nextDocumentId>" --offset
<nextOffset>` until `complete: true`. If the page truncates, retry the
same cursor with a smaller `--max-bytes` in the supported 4096–65536 byte
range. A packed
page is a `sharedReadPackedPage`; preserve its document order and do not treat a
document with `complete: false` as consumed.

Use `view`/`view_range`, `grep`, and `glob` for file reads. If any `ss-ai`
command returns `{"delivery":"file","path":...}`, read short lines from the
spill path in bounded `view_range` chunks. For an oversized single line, invoke
the resolved `ss-ai` executable with `read-spill --path <descriptor.path>
--offset <offset>`, substitute the descriptor path, and advance `--offset`
until `complete` is true. Do not rerun the original command or use shell file
I/O. Write JSON with whichever native file-writing tool is available (`create`
or `apply_patch`, using `*** Add File` for a new file) and pass only file paths
to native commands.

The `workflowData` document contains the common rules from `workflow-data.md`
and only the phase's canonical data guide: `data-guides/focus-areas.md` for `focusAreas`,
`data-guides/review-coverage.md` for `review`, or the embedded semantic-filter
decision contract for `filter`. The builder combines their text with normalized
LF line endings into an attempt-local snapshot; do not reread the source guides
separately. References and overview assignments omit this document because
their outputs are prose. The assignment and saved-query record contracts are
documented in `data-guides/worker-inputs.md` for orchestration and tooling, not
mandatory worker reading.

The manifest binds source bytes. A changed shared document is an error: the review orchestrator must prepare a new assignment explicitly. For replacements, the original reviewer ID, inventory snapshots, queue, findings, scope document, and authorizations must agree with the original attempt; use a new attempt directory only to bind a fresh prompt around that preserved state. Building an assignment does not initialize or reset any of those artifacts. Pass targeted repair instructions separately without altering the generated assignment's rules.

Only the explicitly registered shared Markdown documents are eligible for this reader. Canonical PR captures use the query recipe, never this reader or whole-document permission. Overview and references remain untrusted descriptive evidence.

Use existing artifact validators for returned focus-area maps, generated focus areas, grouping drafts, and finding artifacts. Treat the overview as free-form narrative: assess semantic claims and scope preservation, then rely on publication-time hygiene checks for empty text, private-path leakage, and unresolved workflow placeholders. Do not generate one-off parsers.
