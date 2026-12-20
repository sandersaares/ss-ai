# Reconcile review status

```powershell
ss-ai workflow review-status --phase "{{PHASE}}" --manifest-path "{{MANIFEST_PATH}}"
ss-ai workflow aggregate-review-phase --phase "{{PHASE}}" --manifest-path "{{MANIFEST_PATH}}"
```

Retry missing or invalid item attempts in fresh ordinal paths. Once the
aggregate exists, treat it as authoritative and do not revisit late output.