# Worker inputs and saved queries

Paths in this guide are relative to the skill root.

The coordinator binds every source-dependent worker to one `reviewSource`
record. Its `sourceRoot` is passed as `SOURCE_ROOT`; pinned records also pass
`PINNED_COMMIT` from `pinnedCommit` and `SOURCE_GENERATION` from `generation`.
Workers read reviewed source exclusively from that verified root. They never
create or remove worktrees, run `git checkout`, or mutate checkout state. A
missing source root, or disagreement with the immutable `scope`, is a blocker
reported to the orchestrator rather than a reason to resolve an ad-hoc
checkout. The `focusAreasStage2` phase may carry null `sourceRoot`,
`sourceGeneration`, and `pinnedCommit` only when its verified active
instruction snapshot contains user instructions only, no source expectations
were supplied, and repository instructions were not authorized. A present
source record is always verified and populates the source fields.

`workerAssignment` v4 binds a bounded phase, its resume flag, optional
canonical capture path (null when absent), diagnostics path, phase selectors,
and `sharedDocument` records. Its `sourceRoot`, `sourceGeneration`, and
`pinnedCommit` fields are all present or all null. Supported phases are
`references`, `fileGroups`,
`focusAreas`, `focusAreasStage2`, `overview`, `filter`, `review`, `autoApprove`,
`writeup`, and `adjudicate`. A `filter` assignment requires `groupId` and
`manifestPath`; `review` requires `reviewerId`, `manifestPath`, and
`progressPath`; `autoApprove` requires `manifestPath`, `shardManifestPath`, and
`shardId`; `writeup` requires `manifestPath`, `reviewerId`, `writeupId`,
`stagingPath`, and `queuePath`; and `adjudicate` requires `candidatesPath`,
the complete authorized `clusterIndices` array, `componentId`, grouping and
component-size metadata, and `requiresCoordinatorReconciliation`. The envelope
also binds each authorized finding identifier to its immutable reviewer
artifact path. The envelope
may additionally bind
`continuationPath` and `sourceSnapshotPath` only for focus-area preparation.
Document IDs name the rendered prompt, scope, focus area, focus-area catalog,
overview, references, workflow-data guidance, or query recipe. Each record has
an absolute path, byte hash, UTF-8 byte count, and line count (including a
terminal empty line).
Assignment envelopes use `schemaVersion: 4`. Saved-query and diagnostics
envelopes use `schemaVersion: 1`.

| Phase | Required selectors or paths | Document roles |
| --- | --- | --- |
| `references` | `scopePath` | `prompt`, `scope`, optional query recipe |
| `fileGroups` | `scopePath` | `prompt`, `scope`, `workflowData`, optional query recipe |
| `focusAreas` | `scopePath`; optional continuation | `prompt`, `scope`, `workflowData`, optional query recipe |
| `focusAreasStage2` | active `sourceSnapshotPath`; optional continuation and scope | `prompt`, `workflowData`, optional scope/query recipe |
| `overview` | `scopePath` | `prompt`, `scope`, `references`, optional query recipe |
| `filter` | `scopePath`, `groupId`, filter manifest | `prompt`, `scope`, `workflowData`, focus-area catalog, overview, optional query recipe |
| `review` | `scopePath`, manifest, reviewer ID | `prompt`, `scope`, `workflowData`, references, focus area, overview, optional query recipe |
| `autoApprove` | `scopePath`, review-work manifest, active shard manifest, shard ID | `prompt`, `scope`, `workflowData`, auto-approval rules, optional query recipe |
| `writeup` | `scopePath`, manifest, reviewer ID, writeup ID, queue, staging path | `prompt`, `scope`, optional query recipe |
| `adjudicate` | candidates, authorized cluster indices, component metadata, optional manifest | `prompt`, `workflowData`, candidates and cluster reader inputs, optional query recipe |

`FocusAreasContinuation` v2 persists `preparationIdentity`, `generationId`,
`preparationState`, generation-local `sourceSnapshotPath`, `continuationStage`,
and one tagged `validatedOutcome`. An outcome is an artifact path with its
digest, a bounded status summary, or an immutable leaf-batch manifest binding
with its aggregate outcome. Source-root maps and free-form leaf results are not
part of this contract.

Coordinator dispatch queues are separate from worker assignments. Phase 2A
`filterGroups` and Phase 2B `focusAreas` queues use schema version 2 and retain
an authoritative `claimed` array. A batch-prepared claim records `attemptName`,
absolute `attemptDirectory` and `assignmentPath`, and `claimedAtUtc`. All
attempt fields are populated together. Replacement assignment preparation
updates the existing claim in place rather than adding a duplicate item ID.
Review the persisted claim, pool ledger, and live agents by `attemptName`
before recovering an uncertain launch.

Phase 2B and Phase 2C ledger attempts retain their runtime state. Phase 2C
writeup claims are separate durable records for
`(reviewerId, writeupId)` and persist a discoverable `attemptName`, attempt
directory, assignment path, and claim time; runtime dispatch state belongs to
the writeup ledger.
Each immutable assignment binds its own `finding.json`. A replacement gets a
fresh attempt after the coordinator reconciles any durable output from the
prior attempt; insufficient-evidence clarification never changes the durable
writeup identity.

The `scope` record is the review's immutable content-selection and
authorization contract. It identifies change or existing-state mode, the
complete content boundary, pinned commit or immutable content-snapshot
identity, comparison or diff-capture identity, pre-existing finding policy,
and repository-instruction authorization. Preparation and
review workers read this exact record; replacements reuse its path and bytes
rather than resolving scope again. The assignment prompt also repeats the two
authorization switches used by the native builder, so replacement dispatch
must preserve them.

Pull request freshness may publish a new immutable scope snapshot for a
changed checked capture under a distinct path. Its preparation assignments
bind to that new snapshot while the earlier scope, work manifest, inventories,
and review assignments remain historical inputs to the completed review. A
replacement never switches snapshots; it resumes the scope of the assignment
it replaces.

The assignment builder supplies `workflowData` only to phases that produce
structured drafts. Its document contains `workflow-data.md` followed by the
phase's canonical data guide, with LF line endings and no summaries or unrelated
guides. References and overview workers produce prose and receive no
`workflowData` document.
Filter assignments inherit `scopePath`, `overviewPath`,
`includePreExisting`, and `repositoryInstructions` from `reviewFilter`;
conflicting switches are rejected. Their document set is exactly prompt, scope,
workflow data, focus-area catalog, and overview, plus an optional query recipe.
Every initial or replacement assignment for a group remains bound to those
same snapshots and authorizations.

The auto-approval `prompt` resolves `SHARD_MANIFEST_PATH`, `SHARD_ID`,
`SHARD_INPUT_PATH`, `STAGING_DECISION_PATH`, and `SHARD_MAX_LINE_BYTES` from the
active pass. Its scope is the manifest's active immutable classification scope;
its optional capture and verified source binding must match exactly. The
builder rejects a retired or stale-source pass, changed bound inputs, a
review-work manifest, scope, context, source, or authorization mismatch, and an
unknown shard ID.

Every prepared dispatch returns an opaque `dispatchPrompt`. Forward it
verbatim: do not summarize, truncate, or rewrite paths. It bootstraps
`worker-document --all`; document metadata remains in the reader response.
Use `prepare-writeup-assignments` with reconciled
`--item reviewerId:writeupId` values for Phase 2C and
`prepare-adjudicator-assignments` for Phase 3 cluster batches.

The prepared reader's single-document mode returns `sharedReadPage` slices with
UTF-16 code-unit offsets and lengths. Its `--all` mode is the preferred primary
read and returns one `sharedReadPackedPage` containing ordered `documents`,
`nextDocumentId`, `nextOffset`, and `complete`. The default serialized page
budget is 16 KiB; callers may retry a truncated page at the same cursor with
smaller
`--max-bytes` in the 4096–65536 byte range. `complete: true` has null
continuation fields; otherwise the next call continues at the named document
and UTF-16 offset. The dispatch prompt supplies direct native commands.
Every delivered document includes `path`, `sizeBytes`, and `lineCount`.
The initial packed page also contains `documentManifest` for every assigned
document. A `review` assignment can include observational
`fileStatus.progressExists`; a `writeup` assignment can include
`stagingExists` and `stagingValidJson`. Prefer a later `start-review` or
`get-pending-writeup` probe over this initial snapshot.
If the initial manifest cannot fit with document content under the requested
budget, the command delivers the complete initial page as a spill descriptor.
Read that page through `read-spill`, then continue through its packed cursor.
Use the packed cursor by supplying both `--document-id` and `--offset`.

If any `ss-ai` result is `{"delivery":"file","path":...}`, read that path in
bounded `view_range` chunks or with `grep`; never rerun the command or use
shell file I/O. Write JSON with whichever native file-writing tool is available
(`create` or `apply_patch`, using `*** Add File` for a new file) and pass
`--*-path` arguments.
Only assigned Markdown documents belong to shared reading; PR captures never do.
Use the phase's matching `prepare-next-*`, `prepare-writeup-*`, or
`prepare-adjudicator-*` recipe for initial rolling-pool batch dispatch, and use
`pwsh-calls/prepare-worker-assignment.md` for creation and consumption.

`queryRequest` stores absolute capture paths, canonical snapshot hashes,
normalized `queryOptions`, their combined `requestId`, a diagnostics path, and
`lastPage` and `lastPageCursor`. Comparison path and baseline identity are null
outside a changes query. Both page fields are null before any page is delivered.
A stored `queryPage` has explicit `complete` and nullable `nextCursor`;
`lastPageCursor` is its starting cursor, empty for the first page.
Before replay or continuation, the reader regenerates that page from the bound
capture and selectors and requires exact agreement, including item structure,
content, and continuation. The default read replays the validated page;
`--next` advances, and `--restart` explicitly rebinds snapshots.
Use `pwsh-calls/query-pr-context.md` for the native context commands.
Do not edit these records or substitute their paths
for canonical capture paths at validation/publication boundaries.

`inputDiagnostics` contains required nonnegative counters, including explicit
zeros. `firstActivityAtUtc` is optional and, once present, is never replaced;
`worker-document --all` writes it from its injected clock on the first packed
read. The prepared writers serialize observations under a lock, including
concurrent reads within one assignment. Temporary diagnostic lock contention
uses bounded retries; persistent contention and other I/O failures remain
errors. The reporting command also validates the record. Use
`pwsh-calls/input-diagnostics.md` to record externally observed failures and
compare separately stored measured baseline and current-run totals.
