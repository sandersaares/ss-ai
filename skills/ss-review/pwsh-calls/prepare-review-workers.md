# Prepare review workers

```powershell
ss-ai workflow prepare-review-workers --manifest-path "{{MANIFEST_PATH}}" --session-state "{{SESSION_STATE}}" --skill-root "{{SKILL_ROOT}}" [--count "{{COUNT}}"] [--include-open-assignments] [--context-path "{{CONTEXT_PATH}}"] [--expected-commit "{{PINNED_COMMIT}}"] --expected-generation "{{SOURCE_GENERATION}}"
```

Dispatch every returned immutable assignment directly. The coordinator does not
claim a shared runtime queue. Normal continuous sliding-window refill omits
`--include-open-assignments` so in-flight open assignments remain owned by
their existing workers. Use `--include-open-assignments` only for explicit
crash recovery after determining that an abandoned worker will not resume.
