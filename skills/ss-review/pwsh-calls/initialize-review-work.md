```text
ss-ai workflow create-review-work --inventory-path "{{SESSION_STATE}}/file-inventory.json" --file-groups-path "{{SESSION_STATE}}/file-inventory-grouped.json" --focus-area-directory "{{SESSION_STATE}}/focus-areas" --session-state "{{SESSION_STATE}}" --repository-root "{{REPOSITORY_ROOT}}" --artifact-directory "{{SESSION_STATE}}/findings" --output-directory "{{SESSION_STATE}}/review-work"
```

Placeholders to replace:

| Placeholder | Description |
|-------------|-------------|
| `SESSION_STATE` | Session state directory for this review. |
| `REPOSITORY_ROOT` | Absolute root of the repository under review, used for declared repository-relative path scopes. |
| `MAX_GROUPS_PER_REVIEWER` | Optional positive override. Omit the argument to retain the default cap of `1`. |

The JSON result names `manifestPath`, the snapshotted `inventoryPath` and `fileGroupsPath`, and `focusAreaQueuePath`, and reports file, group, reviewer, `dispatchCount`, and `excludedReviewerCount` counts. The command checks the preparation identity and captures focus-area files in review work while holding the session operation lock. Read the manifest's `reviewers` array as the complete expected coverage. It assigns each focus-area work item a `reviewerId`, `focusAreaId`, `focusArea` snapshot path, `shardIndex`, `shardCount`, `assignedGroupIds`, private `fileGroupQueuePath`, `artifactPath`, and `dispatch` (`review` or `excluded`). Pass these paths to workers rather than constructing or editing queue state manually.

Omit `--max-groups-per-reviewer` to use the default cap of `1`, which gives each
normal reviewer one pending, non-excluded group. Add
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
review work. `reviewWork` schema version `2` requires `focusAreaId`,
`shardIndex`, `shardCount`, and `assignedGroupIds`; `fileGroupJournal` schema
version `5` requires `assignedGroupIds`.

The command initializes artifacts and journals, expanding provable path exclusions into ordinary per-file records. Entirely excluded groups are already journaled; entirely excluded focus areas have validated complete, empty artifacts and are absent from the dispatch queue. Missing path metadata, semantic conditions, and uncertainty retain review work. Set `RESUME_FLAG` to `--resume` even for first dispatch to preserve prepared state. Never remove excluded assignments from the manifest.

Run at the start of phase 2. A stale identity or changed focus-area generation stops initialization; restart focus-area preparation rather than substituting another identity. Existing output, empty inputs, malformed inventory, or groups that omit, duplicate, alter, or exceed the allowed bounds produce an error. Group validation runs before creating the output directory: if that validation fails and the directory does not exist, regenerate the groups with the reported errors and retry this command. Apply [error recovery](../error-recovery.md) to other errors while preserving existing state. Resume active work using the existing manifest and queues, not by initializing them again. If initialization left a partial directory without a manifest, report it and do not dispatch workers from it.
