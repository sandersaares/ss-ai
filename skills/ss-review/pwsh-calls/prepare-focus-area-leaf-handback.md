# Stage 1: prepare a nested-dispatch hand-back

Use this command only when native nested dispatch is unavailable or the runtime
rejects a required `reasoning_effort`, `context_tier`, or `mode` setting:

```text
ss-ai workflow prepare-focus-area-leaf-handback --session-state "{{PREPARATION_STATE}}" --batch-manifest-path "{{BATCH_MANIFEST_PATH}}" --skill-root "{{SKILL_ROOT}}" --blocker "{{BLOCKER}}" [--continuation-gate "{{CONTINUATION_GATE}}"] [--output-path "{{OUTPUT_PATH}}"]
```

| Placeholder | Description |
| --- | --- |
| `PREPARATION_STATE` | Absolute active preparation generation directory. |
| `BATCH_MANIFEST_PATH` | Absolute immutable leaf-batch manifest path. |
| `SKILL_ROOT` | Absolute installed `skills/ss-review` root. |
| `BLOCKER` | Exact technical reason native nested dispatch or a required spawn setting was unavailable or rejected. |
| `CONTINUATION_GATE` | Optional nonempty gate; defaults to the stage's canonical gate. |
| `OUTPUT_PATH` | Optional destination; defaults beside the batch manifest. |

Continue only when the command emits `kind:
"NESTED_TASK_DISPATCH_REQUIRED"` with a nonblank `handbackPath`. Return only
that status and path to the owning orchestrator. Do not hand-author JSON, copy
ready items, or add a model. Timeouts, rate limits, malformed output, and
command failures must follow `error-recovery.md` instead.
