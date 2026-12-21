# Prepare explicit writeup assignments

```powershell
ss-ai workflow prepare-writeup-assignments --manifest-path "{{MANIFEST_PATH}}" --session-state "{{SESSION_STATE}}" --skill-root "{{SKILL_ROOT}}" --item "{{REVIEWER_ID}}:{{WRITEUP_ID}}" [--context-path "{{CONTEXT_PATH}}"] [--expected-commit "{{PINNED_COMMIT}}"] --expected-generation "{{SOURCE_GENERATION}}"
```

Use this command only for explicitly selected retries. Normal writeup dispatch
uses `prepare-writeup-workers`. Each retry worker still writes
a private `attempt-<n>.json` in that item's manifest-owned `outputDirectory`;
the native command reserves the next ordinal and does not modify the phase
aggregate. Retry the same item to reserve another attempt.