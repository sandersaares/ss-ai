# Finding plans

Paths in this guide are relative to the skill root. Plan envelopes use
`schemaVersion: 1`, except `mergePlan`, which uses `schemaVersion: 2`.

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

Use `pwsh-calls/write-workflow-data.md` to write complete multi-item drafts with
`plan-write`, or to initialize and append incremental records:

| Kind | Array field | Item definition |
| --- | --- | --- |
| `mergeCandidates` | `clusters` | `cluster`: `findingIds` array with distinct identifiers. |
| `mergePlan` | `outcomes` | `mergeOutcome`: a `merge` or `keep-separate` record. |
| `updates` | `updates` | `update`: `findingId` and `findingPath`. |
| `removals` | `removals` | `removal`: `findingId` and `reason`. |
| `decisions` | `decisions` | `decision`: `findingId`, `decision`, optional `reason` and `feedback`. |

Candidate clusters need at least two distinct IDs. A `merge` outcome has
`decision: "merge"`, a nonempty `clusterIndices` array of distinct non-negative
integers, at least two distinct `sourceFindingIds`, and a nonempty
`findingPath`. The indices identify zero-based clusters in
`merge-candidates.json`. A `keep-separate` outcome has
`decision: "keep-separate"`, `clusterIndices` with exactly one index,
`findingIds`, and a nonempty `reason`. It binds to that one candidate cluster,
and its `findingIds` must exactly match that cluster's finding IDs.

Every candidate cluster requires an outcome in `merge-plan.json`. An explicitly
empty merge plan is valid only when the candidate plan has an empty `clusters`
array. A missing named plan or missing array is never valid. Consolidation
verifies candidate cluster coverage, index bounds, finding membership, and
decision conflicts before it carries any unmerged finding forward.

An adjudicator submits a `MergeClusterOutcomeFile` envelope with
`schemaVersion: 1`, the absolute `mergeCandidatesPath`, the candidate plan's
exact `mergeCandidatesSha256`, the selected `clusterIndices`, and an `outcomes`
array. The selected indices must be unique, and every outcome must claim only
selected clusters. Validation binds the envelope to the exact candidate-plan
bytes and to the immutable adjudication assignment beside the draft. The
selected `clusterIndices` must exactly equal that assignment's authorization.
Validation rejects bare outcome records or outcomes-only wrappers.

Overlapping candidate clusters remain permitted hypotheses. One reconciled
merge outcome can list all covered `clusterIndices` when one decision resolves
overlapping clusters. Multiple disjoint `merge` outcomes can reference the same
cluster index when one candidate cluster splits into separate merges. A merge's
`sourceFindingIds` must be connected through the candidate clusters named by
its `clusterIndices`, and each claimed cluster must contribute at least two
findings to `sourceFindingIds`. This prevents one merge outcome from combining
disjoint candidate clusters. Every `sourceFindingId` belongs to the clusters
named by that outcome, and merge outcomes do not share source finding IDs. A
`keep-separate` outcome cannot share a cluster index with another outcome. A
`merge` outcome cannot merge two or more findings from a cluster marked
`keep-separate`. When an overlapping cluster belongs in the same merge,
reconcile the clusters into one `merge` outcome that covers every relevant
`clusterIndices` value instead of keeping one cluster separate. Resolve these
relationships during adjudication; consolidation rejects conflicting or
incomplete plans.

If consolidation reports a missed cluster, append an independent outcome with
`ss-ai workflow plan-append --kind mergePlan`, including a compatible
`keep-separate` outcome whose cluster shares a finding with an existing merge.
Use `--replace-index` only when a new merge extends one existing merge. When a
new merge combines multiple existing merges, initialize a fresh merge plan at a
new path with `ss-ai workflow plan-initialize --kind mergePlan`, append all
reconciled outcomes to it, and run consolidation with that new plan path.

Finding paths resolve relative to the item draft during append and remain
absolute in the plan. Update, removal, and decision consumers require a
nonempty plan. Before adjudication, execute
`pwsh-calls/validate-finding-candidates.md` to check candidate IDs against the
generated index.

`plan-write` supports every kind above. It validates the complete envelope,
duplicate identifiers, pairwise conflicts, and kind-specific fields before
publishing. For Phase 5, supply the shard manifest and shard identifier. The
native writer requires exact shard coverage by default, permits only
`auto-approved` and `needs-audit`, rejects feedback and `recordedUtc`, requires
a trimmed non-empty `reason`, and rejects a missing, foreign, or blank-reason
identifier without creating the staging path. `--allow-partial-subset` permits
only a nonempty subset when the orchestrator explicitly recovers a stopped
worker. A draft path must differ from the plan path, and an exact retry is
idempotent; different existing content is rejected.

Writers wait through temporary sibling-lock contention and publish complete
records atomically. Exact append retries do not duplicate records; conflicting
repeated finding IDs are rejected. A plan belongs to one orchestrator; workers
submit typed item drafts, not edits to the shared file. Correct accepted items
with the writer's explicit `--replace-index`; it preserves array order and
validates the whole resulting document. Finding content follows `review.md`
and uses the existing finding commands for persistence.
