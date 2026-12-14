```text
ss-ai workflow create-review-work --filter-manifest-path "{{SESSION_STATE}}/review-filter/manifest.json" --artifact-directory "{{SESSION_STATE}}/findings" --output-directory "{{SESSION_STATE}}/review-work"
```

Placeholders to replace:

| Placeholder | Description |
|-------------|-------------|
| `SESSION_STATE` | Session state directory for this review. |
| `MAX_GROUPS_PER_REVIEWER` | Optional positive override. Omit the argument to retain the default cap of `2`. |

The JSON result names `manifestPath`, the snapshotted `inventoryPath`,
`fileGroupsPath`, `focusAreaQueuePath`, and `filterDecisionsPath`, and reports
`reviewerCount`, `dispatchCount`, `excludedReviewerCount`, `fileCount`,
`focusAreaCount`, `groupCount`, `maxGroupsPerReviewer`, and `snapshot`. The
command accepts only a successfully sealed filter manifest, copies its sealed
decisions into review work, and hashes that copy. Read the manifest's
`reviewers` array as complete expected coverage. Each work item has a
`reviewerId`, `focusAreaId`, `focusArea` snapshot path, `shardIndex`,
`shardCount`, `assignedGroupIds`, private `fileGroupQueuePath`, `artifactPath`,
and `dispatch` (`review` or `excluded`). Pass these paths to workers rather
than constructing or editing queue state manually.

Omit `--max-groups-per-reviewer` to use the default cap of `2`, which gives each
normal reviewer up to two pending, non-excluded groups. Add
`--max-groups-per-reviewer "{{MAX_GROUPS_PER_REVIEWER}}"` only for an explicit
override.

The command creates balanced reviewer shards from each focus area's pending,
non-excluded groups. When a focus area has `M` such groups and `M` exceeds
configured cap, it emits `K = ceil(M / max_groups_per_reviewer)`
entries named `focus-NNN-p01` through `focus-NNN-pKK`. Every entry retains
`focusAreaId: "focus-NNN"`. When `M` does not exceed the cap, including when
`M == 0`, it emits one unsuffixed `focus-NNN` entry with `shardIndex: 1` and
`shardCount: 1`. Mixed groups retain their pre-excluded files in the owning
shard, while wholly excluded groups belong to `p01` and receive no pending
review work. `reviewWork` schema version `3` requires `focusAreaId`,
`shardIndex`, `shardCount`, and `assignedGroupIds`; `fileGroupJournal` schema
version `6` requires `assignedGroupIds` and `detectionStatus`. Wholly excluded
reviewers start with `detectionStatus: "complete"`; review dispatches start
with `detectionStatus: "open"`. Reviewer artifacts use schema version 3 and do
not carry `status`.

The command initializes artifacts and journals from the sealed semantic
decisions. Relevant groups become pending work. Excluded groups become completed
per-file assessments whose scope and reason identify the precursor decision.
An entirely excluded focus area has one `dispatch: "excluded"` reviewer, an
empty reviewer artifact, a detection-complete journal, and no dispatch-queue
item. Set
`RESUME_FLAG` to `--resume` even for first dispatch to preserve prepared state.
Never remove excluded assignments from the manifest.

Run after `validate-review-filter --seal` in Phase 2B. An unsealed or changed
filter is an error; repair and seal the filter before retrying. Existing output,
empty inputs, malformed inventory, or groups that omit, duplicate, alter, or
exceed the allowed bounds also fail. Apply [error recovery](../error-recovery.md)
while preserving existing state. Resume active work using the existing manifest
and queues, not by initializing them again. If initialization left a partial
directory without a manifest, report it and do not dispatch workers from it.
