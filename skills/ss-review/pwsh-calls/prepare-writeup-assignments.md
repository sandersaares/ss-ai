# Prepare explicit writeup assignments

```powershell
ss-ai workflow prepare-writeup-assignments --manifest-path "{{MANIFEST_PATH}}" --session-state "{{SESSION_STATE}}" --output-directory "{{ATTEMPT_PARENT}}" --skill-root "{{SKILL_ROOT}}" --item "{{REVIEWER_ID}}:{{WRITEUP_ID}}" [--expected-commit "{{PINNED_COMMIT}}"] --expected-generation "{{SOURCE_GENERATION}}"
```

Use this command only for explicitly selected writeups. Each worker still writes
a private attempt output; do not modify the phase aggregate.