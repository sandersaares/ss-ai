# Prepare classification shards

```powershell
ss-ai workflow audit-prepare-classification-shards --session-state "{{SESSION_STATE}}" --artifact-path "{{FINDINGS_PATH}}" --decisions-path "{{DECISIONS_PATH}}" --manifest-path "{{MANIFEST_PATH}}" --scope-path "{{SCOPE_PATH}}" --output-directory "{{CLASSIFICATION_DIRECTORY}}" --max-items "{{MAX_ITEMS}}" --max-bytes "{{MAX_BYTES}}"
```

The command creates one immutable pass with shard inputs and private output
directories. After direct worker dispatch, use `review-status` and
`aggregate-review-phase` with the pass manifest.