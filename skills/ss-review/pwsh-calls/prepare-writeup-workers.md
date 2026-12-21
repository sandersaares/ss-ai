# Prepare writeup workers

```powershell
ss-ai workflow prepare-writeup-workers --manifest-path "{{MANIFEST_PATH}}" --session-state "{{SESSION_STATE}}" --skill-root "{{SKILL_ROOT}}" --count "{{COUNT}}" [--context-path "{{CONTEXT_PATH}}"] [--expected-commit "{{PINNED_COMMIT}}"] --expected-generation "{{SOURCE_GENERATION}}"
```

Dispatch the returned writeup inputs after Phase 2B aggregate publication.
