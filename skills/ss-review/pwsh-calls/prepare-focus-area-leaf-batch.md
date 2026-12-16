# Prepare a focus-area leaf batch

Use the active canonical generation directory as `PREPARATION_STATE`. For
reference expansion or chapter categorization, `ASSIGNMENT_PATHS_FILE` contains
one JSON array of absolute immutable assignment paths. For verification stages,
pass the exact generation map path and, for targeted shard repair, the bound
selection path.

```text
ss-ai workflow prepare-focus-area-leaf-batch --session-state "{{PREPARATION_STATE}}" --stage "{{STAGE}}" --skill-root "{{SKILL_ROOT}}" [--assignment-paths-file "{{ASSIGNMENT_PATHS_FILE}}"] [--map-path "{{MAP_PATH}}"] [--selection-path "{{SELECTION_PATH}}"]
```

The command validates every individual assignment and generation binding, then
writes an immutable `leaf-batches/<batchId>.manifest.json` and initial sibling
dispatch journal. Retain the returned manifest path and digest; do not modify
the manifest.
