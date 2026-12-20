# Prepare one worker assignment

```powershell
ss-ai workflow worker-assignment --phase "{{PHASE}}" --session-state "{{SESSION_STATE}}" --skill-root "{{SKILL_ROOT}}" --output-directory "{{ATTEMPT_DIRECTORY}}" [--manifest-path "{{MANIFEST_PATH}}"] [--filter-manifest-path "{{FILTER_MANIFEST_PATH}}"] [--group-id "{{GROUP_ID}}"] [--reviewer-id "{{REVIEWER_ID}}"] [--writeup-id "{{WRITEUP_ID}}"] [--scope-path "{{SCOPE_PATH}}"] [--expected-commit "{{PINNED_COMMIT}}"] --expected-generation "{{SOURCE_GENERATION}}"
```

Use phase prepare commands for normal dispatch. Use this single-item command only
for an explicit assignment or retry. Each launch receives a unique private
attempt directory.