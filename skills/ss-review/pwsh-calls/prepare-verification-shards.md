# Stage 1: prepare scope-verification shards

```text
ss-ai workflow prepare-verification-shards --session-state "{{PREPARATION_STATE}}" --map-path "{{MAP_PATH}}" --skill-root "{{SKILL_ROOT}}" [--selection-path "{{SELECTION_PATH}}"] [--after "{{AFTER}}"] --limit "{{LIMIT}}" --max-bytes "{{MAX_BYTES}}"
```

| Placeholder | Description |
| --- | --- |
| `PREPARATION_STATE` | Absolute active focus-area generation directory. |
| `MAP_PATH` | Absolute `focus-area-map.json` path. |
| `SKILL_ROOT` | Absolute installed `ss-review` skill root. |
| `SELECTION_PATH` | Optional absolute `CategorySelection` v2 path for targeted re-verification. Omit for the whole map. |
| `AFTER` | Exact opaque `nextAfter` cursor from the previous page. Omit for the first call. |
| `LIMIT` | Positive page item limit. Omit for the native default. |
| `MAX_BYTES` | Response budget from 4096 through 65536. Omit for the native default. |

The command writes all immutable assignments for the current map digest. Its
items contain `shardId`, `mode`, `attemptName`, `assignmentPath`,
`draftInputPath`, and `dispatchPrompt`. Each assignment binds canonical
`skillRoot`, `executable`, `errorRecoveryPath`, `formatGuidePath`,
`focusAreasGuidePath`, `inspectMapRecipePath`, and
`updateVerificationRecipePath` fields. Dispatch every prompt unchanged; the
leaf reads the assignment directly with `view` and uses only those bound
bootstrap paths. Each assignment also binds `targetChapters` with
`chapterId`, `categoryId`, and `expectedDigest`; unchanged verified chapters
carry forward and do not receive redundant semantic re-judgment. Persist every
attempt handle before launch. Pass `nextAfter`
unchanged until `complete: true`; this cursor is opaque and bound to the
verification round, map, and selection, so never reuse it after starting
another round. The native fast paths confirm an empty map, combine
verification and finalization for one category, assign one category per shard
through 16 categories, and bin-pack larger maps without splitting categories.
