# Aggregate a review phase

```powershell
ss-ai workflow aggregate-review-phase --phase "{{PHASE}}" --manifest-path "{{MANIFEST_PATH}}"
```

Valid phases are `filter`, `detection`, `writeups`, and `classification`. The
command publishes the phase aggregate once; a resume treats existing output as
authoritative.
