# Reconcile a focus-area leaf batch

```text
ss-ai workflow reconcile-focus-area-leaf-batch --session-state "{{PREPARATION_STATE}}" --batch-manifest-path "{{BATCH_MANIFEST_PATH}}" --skill-root "{{SKILL_ROOT}}" [--continuation-output-path "{{CONTINUATION_OUTPUT_PATH}}"]
```

The command distinguishes retryable missing observations in
`incompleteItemIds` from current-digest defects and omissions in
`needsRepairItemIds`. It never emits continuation while dispatching, active, or
uncertain items remain. On a complete drain, the optional output is a validated
`FocusAreasContinuation` v2 with a tagged `leafBatch` outcome.
