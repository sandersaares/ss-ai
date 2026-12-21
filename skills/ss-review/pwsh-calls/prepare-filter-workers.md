# Prepare filter workers

```powershell
ss-ai workflow prepare-filter-workers --manifest-path "{{FILTER_MANIFEST_PATH}}" --session-state "{{SESSION_STATE}}" --skill-root "{{SKILL_ROOT}}" --count "{{COUNT}}" [--context-path "{{CONTEXT_PATH}}"] [--expected-commit "{{PINNED_COMMIT}}"] --expected-generation "{{SOURCE_GENERATION}}"
```

Each returned input has one manifest-owned private output directory.
