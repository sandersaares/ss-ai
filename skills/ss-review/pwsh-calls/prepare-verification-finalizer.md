# Stage 1: prepare the whole-map finalizer

```text
ss-ai workflow prepare-verification-finalizer --session-state "{{PREPARATION_STATE}}" --map-path "{{MAP_PATH}}" --skill-root "{{SKILL_ROOT}}"
```

| Placeholder | Description |
| --- | --- |
| `PREPARATION_STATE` | Absolute active focus-area generation directory. |
| `MAP_PATH` | Absolute verified `focus-area-map.json` path. |
| `SKILL_ROOT` | Absolute installed `ss-review` skill root. |

The command verifies that the authoritative `scope-verification.json` has no
remaining, defect, or stale chapters for the current map digest. It then
allocates a new immutable attempt and returns `attemptName`, `assignmentPath`,
`draftInputPath`, and a constant-size `dispatchPrompt`. Each assignment binds
canonical `skillRoot`, `executable`, `errorRecoveryPath`, `formatGuidePath`,
`focusAreasGuidePath`, `inspectMapRecipePath`, and
`updateVerificationRecipePath` fields. Dispatch that prompt unchanged; the
leaf reads the assignment directly with `view` and uses only those bound
bootstrap paths. The finalizer must read
status, omissions, whole-map summary, and comparisons from native paged
commands; do not supply inline shard summaries. Independently validate its
durable final record before publication.
