# Finding plans

Paths in this guide are relative to the skill root. Plan envelopes use
`schemaVersion: 1`, except `mergePlan`, which uses `schemaVersion: 2`.

`ss-ai workflow finding-index` produces the `findingIndex` schema: `schemaVersion: 1` and
a required `findings` array of `findingIndexEntry` records. Every entry has a
unique `id`, `reviewerId`, `focusArea`, `title`, `description`, `recommendedAction`,
`anchorPath`, and `impactedPaths` array. Only `followUpThreadId` is optional.
An explicit empty findings array is valid. Both generation and candidate
validation enforce the schema, including when there are no candidate clusters.

Use `pwsh-calls/write-workflow-data.md` to initialize and append records:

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
`decision: "keep-separate"`, the same `clusterIndices` contract, and a nonempty
`reason`.

Every candidate cluster requires an outcome in `merge-plan.json`. An explicitly
empty merge plan is valid only when the candidate plan has an empty `clusters`
array. A missing named plan or missing array is never valid. Consolidation
verifies candidate cluster coverage, index bounds, finding membership, and
decision conflicts before it carries any unmerged finding forward.

Overlapping candidate clusters remain permitted hypotheses. One reconciled
merge outcome can list all covered `clusterIndices` when one decision resolves
overlapping clusters. Multiple disjoint `merge` outcomes can reference the same
cluster index when one candidate cluster splits into separate merges, and each
claimed cluster contributes at least one source finding to the outcome. Every
`sourceFindingId` belongs to the clusters named by that outcome, and merge
outcomes do not share source finding IDs. A `keep-separate` outcome cannot
share a cluster index with another outcome. A `merge` outcome cannot merge two
or more findings from a cluster marked `keep-separate`. When an overlapping
cluster belongs in the same merge, reconcile the clusters into one `merge`
outcome that covers every relevant `clusterIndices` value instead of keeping
one cluster separate. Resolve these relationships during adjudication;
consolidation rejects conflicting or incomplete plans.

Finding paths resolve relative to the item draft during append and remain
absolute in the plan. Update, removal, and decision consumers require a
nonempty plan. Before adjudication, execute
`pwsh-calls/validate-finding-candidates.md` to check candidate IDs against the
generated index.

Writers wait through temporary sibling-lock contention and publish complete
records atomically. Exact append retries do not duplicate records; conflicting
repeated finding IDs are rejected. A plan belongs to one orchestrator; workers
submit typed item drafts, not edits to the shared file. Correct accepted items
with the writer's explicit `--replace-index`; it preserves array order and
validates the whole resulting document. Finding content follows `review.md`
and uses the existing finding commands for persistence.
