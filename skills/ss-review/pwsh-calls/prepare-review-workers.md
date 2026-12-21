# Prepare review workers

```powershell
ss-ai workflow prepare-review-workers --manifest-path "{{MANIFEST_PATH}}" --session-state "{{SESSION_STATE}}" --skill-root "{{SKILL_ROOT}}" [--count "{{COUNT}}"] [--context-path "{{CONTEXT_PATH}}"] [--expected-commit "{{PINNED_COMMIT}}"] --expected-generation "{{SOURCE_GENERATION}}"
```

Dispatch every returned immutable assignment directly. The coordinator does not
claim a shared runtime queue.
