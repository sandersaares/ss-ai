# Stage 1: plan and advance review dispatch

```text
ss-ai workflow advance-review --pool reviewers --manifest-path "{{MANIFEST_PATH}}" --session-state "{{SESSION_STATE}}" --skill-root "{{SKILL_ROOT}}" [--output-directory "{{ATTEMPT_PARENT}}"] [--context-path "{{CONTEXT_PATH}}"] [--runtime-agents-path "{{RUNTIME_AGENTS_PATH}}"] [--apply-reconcile] [--expected-commit "{{PINNED_COMMIT}}"] --expected-generation "{{SOURCE_GENERATION}}" --max-bytes "{{MAX_BYTES}}"
```

| Placeholder | Description |
| --- | --- |
| `MANIFEST_PATH` | Absolute `review-work/manifest.json` path. |
| `SESSION_STATE` | Absolute review session-state directory. |
| `SKILL_ROOT` | Absolute installed `ss-review` skill root. |
| `ATTEMPT_PARENT` | Optional parent for immutable reviewer attempts. |
| `CONTEXT_PATH` | Optional pull-request capture path. |
| `RUNTIME_AGENTS_PATH` | Optional scoped runtime-agent JSON snapshot. |
| `PINNED_COMMIT` | Current full pinned source commit, when present. |
| `SOURCE_GENERATION` | Expected authoritative source generation. |
| `MAX_BYTES` | Native reviewer batch response budget. |

The result contains one `nextAction`: `RunTasks`, `WaitForTasks`,
`NeedReconciliation`, `NeedAgentJudgment`, or `PhaseComplete`. Execute
`RunTasks` and bind the exact batch identity. Use the named recovery recipes
for reconciliation or judgment. Do not reinterpret or re-claim a returned
batch.
