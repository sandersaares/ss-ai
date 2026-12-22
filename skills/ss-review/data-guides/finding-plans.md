# Finding plans

Paths in this guide are relative to the skill root. Plan envelopes use
`schemaVersion: 1`, except `mergePlan`, which uses `schemaVersion: 3`.

`ss-ai workflow finding-index` produces the `findingIndex` schema: `schemaVersion: 1` and
a required `findings` array of `findingIndexEntry` records. Every entry has a
unique `id`, `reviewerId`, `focusArea`, `title`, `description`, `recommendedAction`,
`anchorPath`, and `impactedPaths` array. Only `followUpThreadId` is optional.
An explicit empty findings array is valid. Both generation and candidate
validation enforce the schema, including when there are no candidate clusters.
The review workflow always supplies `--manifest-path`; the command first runs
the Phase 2C `validate-review-work --phase writeups` gate before reading
reviewer artifacts. The standalone schema remains unchanged.
Phase 3 consolidation also supplies the manifest path, so both entry commands
reject incomplete Phase 2C materialization before reading reviewer sources.

Use [`pwsh-calls/write-workflow-data.md`](../pwsh-calls/write-workflow-data.md) to write complete multi-item drafts with
`plan-write`, or to initialize and append incremental records:

| Kind | Array field | Item definition |
| --- | --- | --- |
| `mergeCandidates` | `clusters` | `cluster`: `findingIds` array with distinct identifiers. |
| `mergePlan` | `merges` | `merge`: a positive finding merge. |
| `updates` | `updates` | `update`: `findingId` and `findingPath`. |
| `removals` | `removals` | `removal`: `findingId` and `reason`. |
| `decisions` | `decisions` | `decision`: `findingId`, `decision`, optional `reason` and `feedback`. |

Candidate clusters need at least two distinct IDs. A merge has
a nonempty `clusterIndices` array of distinct non-negative
integers, at least two distinct `sourceFindingIds`, and a nonempty
`findingPath`. The indices identify zero-based clusters in
`merge-candidates.json`.

Every adjudication assignment writes its private `{ "merges": [] }` draft to
the assignment's `outcome.json`. Use the preparation result's
`outcomeDraftPath`; do not repurpose the assignment envelope's `outputPath` as
the adjudication draft path.
An empty array is explicit evidence that the worker keeps every finding in the
assigned unit separate. A missing, corrupt, or invalid output blocks
consolidation. After every assigned output passes validation, native
consolidation permits an explicitly empty aggregate `merges` array and carries
every unmerged finding forward.

An adjudicator submits a `merges`-only draft. Native ingestion derives the
candidate plan, digest, and assigned `clusterIndices` from the immutable
assignment and loaded candidate plan, then validates all positive merges.
Every merge claims only assigned clusters. The native aggregator requires one
valid output for every candidate cluster assignment.

Overlapping candidate clusters remain permitted hypotheses. One reconciled
merge record can list all covered `clusterIndices` when one decision resolves
overlapping clusters. Multiple disjoint `merge` outcomes can reference the same
cluster index when one candidate cluster splits into separate merges. A merge's
`sourceFindingIds` must be connected through the candidate clusters named by
its `clusterIndices`, and each claimed cluster must contribute at least two
findings to `sourceFindingIds`. This prevents one merge record from combining
disjoint candidate clusters. Every `sourceFindingId` belongs to the clusters
named by that record, and merge records do not share source finding IDs. A
When an overlapping cluster belongs in the same merge,
reconcile the clusters into one merge that covers every relevant
`clusterIndices` value instead of keeping one cluster separate. Resolve these
relationships during adjudication; consolidation rejects conflicting or
overlapping merges.

When a connected component is split into bounded units, two outputs must not
claim the same source finding ID. Consolidation reports every overlapping ID
and publishes no result. The coordinator resolves the conflicting merges and
reruns aggregation.

Finding paths resolve relative to the item draft during append and remain
absolute in the plan. Update, removal, and decision consumers require a
nonempty plan. Before adjudication, execute
[`pwsh-calls/validate-finding-candidates.md`](../pwsh-calls/validate-finding-candidates.md) to check candidate IDs against the
generated index.

`plan-write` supports every kind above. It validates the complete envelope,
duplicate identifiers, pairwise conflicts, and kind-specific fields before
publishing. For Phase 5, supply the shard manifest and shard identifier. The
native writer requires exact shard coverage by default, permits only
`auto-approved` and `needs-audit`, rejects feedback and `recordedUtc`, requires
a trimmed non-empty `reason`, and rejects a missing, foreign, or blank-reason
identifier without creating the staging path. A stopped worker keeps its
complete immutable assignment; the coordinator retries it in a fresh ordinal
instead of accepting a partial shard. A draft path must differ from the plan path, and an exact retry is
idempotent; different existing content is rejected.

Writers wait through temporary sibling-lock contention and publish complete
records atomically. Exact append retries do not duplicate records; conflicting
repeated finding IDs are rejected. A plan belongs to one orchestrator; workers
submit typed item drafts, not edits to the shared file. Correct accepted items
with the writer's explicit `--replace-index`; it preserves array order and
validates the whole resulting document. Finding content follows
[finding-writeup.md#authored-finding-content](../finding-writeup.md#authored-finding-content)
and uses the existing finding commands for persistence.
